//! The settings: topics in a list, their rows beside it, and a field that looks through all of
//! them at once.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gfx::{Align, Rect};

use super::dialog::Dialog;
use super::form::End;
use super::load::index_dir;
use super::menu::Item;
use super::openers::SIFT;
use super::place::Place;
use super::App;
use crate::cmd::{Cmd, Keymap};
use crate::config::{Column, Config, Group, Mode, Opener, Script, Tidied, Typing, View};
use crate::store;
use crate::sys::drives::DriveKind;
use crate::sys::fmt;
use crate::ui::{glyph, Button, Scroll, Wid};

/// Every topic: its number in a path, its name and its symbol.
pub const PAGES: [(u8, &str, char); 11] = [
    (0, "General", glyph::SETTINGS),
    (1, "Appearance", glyph::PALETTE),
    (2, "Layout", glyph::PANEL_LEFT),
    (3, "Files and folders", glyph::FOLDER),
    (super::openers::PAGE, "Default apps", glyph::OPEN_WITH),
    (4, "Search", glyph::SEARCH),
    (5, "Accounts", glyph::CLOUD),
    (6, "Keyboard", glyph::KEYBOARD),
    (8, "Automation", glyph::CODE),
    (7, "Windows", glyph::DESKTOP),
    (9, "About", glyph::INFO),
];

/// One of the settings, as something to search for.
pub struct Setting {
    pub page: u8,
    /// The name of the page.
    pub part: &'static str,
    pub glyph: char,
    pub title: String,
    /// What shows it alone when it is typed into the search on the page.
    pub find: String,
    pub words: String,
}

/// What the index says about itself.
#[derive(Clone, Copy)]
pub struct IndexFacts {
    entries: u64,
    updated: i64,
    bytes: u64,
}

impl App {
    /// Shows a topic. Leafing through them doesn't fill the history.
    /// Every single setting, for searching. Shortcuts and types of files are found elsewhere.
    pub fn list_settings(&mut self) -> Vec<Setting> {
        let page = std::mem::take(&mut self.form);
        // Nothing is drawn while something that isn't there is looked for.
        self.form.seek = "\u{1}".into();
        let mut all: Vec<Setting> = Vec::new();
        for (n, part, glyph) in PAGES {
            all.push(Setting { page: n, part: "Settings", glyph, title: part.into(), find: String::new(), words: "settings options".into() });
            if matches!(n, 6 | super::openers::PAGE) {
                continue;
            }
            self.form.listen = Some(Vec::new());
            self.settings_part(n);
            for (head, name, words) in self.form.listen.take().unwrap_or_default() {
                // Rows without a name of their own only list words that fit them.
                let title = if name.chars().next().is_some_and(char::is_uppercase) { name } else { head.clone() };
                if !title.is_empty() && !all.iter().any(|s| s.page == n && s.title == title) {
                    all.push(Setting { page: n, part, glyph, find: title.clone(), title, words: format!("{words} {} {}", head.to_lowercase(), part.to_lowercase()) });
                }
            }
        }
        self.form = page;
        all
    }

    pub fn open_settings(&mut self, n: u8) {
        if !matches!(self.here().place, Place::Settings(_)) {
            return self.go(Place::Settings(n));
        }
        let p = self.here_mut();
        p.place = Place::Settings(n);
        p.scroll = Scroll::default();
        self.form.set("find", "");
        self.save_at = Some(self.ui.now + 2.0);
    }

    pub fn draw_settings(&mut self, side: u8, mut r: Rect, n: u8) {
        let seek = fmt::plain(self.form.text("find").trim());
        self.form.seek = seek.clone();
        self.on_edit("find", move |app| {
            if let Some(p) = app.side_pane(side) {
                p.scroll = Scroll::default();
            }
        });
        let title = PAGES.iter().find(|p| p.0 == n).map_or("Settings", |p| p.1);
        // The list of pages needs room for all of them.
        if r.w > 700.0 && r.h >= 76.0 + 35.0 * PAGES.len() as f32 {
            let mut nav = r.cut_left(226.0);
            let c = self.ui.t.border;
            self.ui.c.line_v(nav.right(), nav.y, nav.h, c);
            nav = nav.inset(14.0, 16.0);
            let f = nav.cut_top(34.0);
            self.field_in(f, "find", "Find a setting");
            nav.cut_top(10.0);
            let first = self.form.next();
            for (i, name, ch) in PAGES {
                let b = nav.cut_top(35.0);
                let b = Rect::new(b.x, b.y, b.w, 33.0);
                let on = i == n && seek.is_empty();
                let id = self.on(move |app| app.open_settings(i));
                let ui = &mut self.ui;
                ui.hit(id, b);
                ui.describe(id, |node| { node.name = name.into(); node.selected = Some(on); });
                if on {
                    let c = ui.t.select;
                    ui.c.round(b, 7.0, c);
                } else {
                    ui.wash(id, b, 7.0);
                }
                // The arrow keys turn the pages, so Tab goes on to what is on this one.
                if on || ui.focus == id || !seek.is_empty() && id == Wid::Act(first) {
                    ui.focus_ring(id, b, 7.0);
                }
                let g = ui.glow(id);
                let (mark, ink) = if on { (ui.t.link, ui.t.text) } else { (ui.t.text2, ui.t.text2.mix(ui.t.text, 0.4 + 0.6 * g)) };
                ui.c.icon(ch, Rect::new(b.x + 11.0, b.y, 16.0, b.h), 14.5, mark);
                ui.text(name, Rect::new(b.x + 37.0, b.y, b.w - 44.0, b.h), ink);
            }
            self.form.pages = first..self.form.next();
        } else {
            let mut top = r.cut_top(56.0).inset(16.0, 11.0);
            let w = (top.w * 0.46).min(240.0);
            let f = top.cut_right(w);
            top.cut_right(8.0);
            self.pick_in(Rect::new(top.x, top.y, top.w.min(240.0), top.h), title, move |_| PAGES.map(|(i, name, ch)| Item::new(name, ch, move |app| app.open_settings(i)).on(i == n)).to_vec());
            self.field_in(f, "find", "Find a setting");
        }
        let (first, land) = (self.form.next(), std::mem::take(&mut self.form.land));
        self.scrolled(side, r, 700.0, move |app| {
            if seek.is_empty() {
                app.form.at.y -= 6.0;
                app.page_title(title);
                app.settings_part(n);
                return;
            }
            let from = app.form.at.y;
            for (i, name, _) in PAGES {
                app.form.part = name;
                app.settings_part(i);
                app.f_end();
            }
            if app.form.at.y == from {
                app.f_gap(60.0);
                let r = app.form.take(24.0);
                let (f, c1, c3) = (app.ui.f.strong, app.ui.t.text, app.ui.t.text3);
                app.ui.c.text("No setting is called that", r, f, Align::Center, c1);
                let r = app.form.take(22.0);
                let (small, key) = (app.ui.f.small, app.keys.label(Cmd::Search));
                app.ui.c.text(&format!("{key} looks through commands, files and everything else."), r, small, Align::Center, c3);
            }
        });
        if land && self.form.next() > first {
            (self.focus, self.ui.focus, self.ui.show_focus) = (super::Focus::Form, Wid::Act(first), self.ui.by_key);
        }
    }

    /// The name of a page, above everything on it.
    pub fn page_title(&mut self, title: &str) {
        let r = self.form.take(40.0);
        let (f, c) = (self.ui.f.huge, self.ui.t.text);
        self.ui.c.text(title, r, f, Align::Left, c);
    }

    fn settings_part(&mut self, n: u8) {
        match n {
            0 => self.settings_general(),
            1 => self.settings_looks(),
            2 => self.settings_layout(),
            3 => self.settings_files(),
            4 => self.settings_search(),
            5 => self.settings_accounts(),
            6 => self.settings_keyboard(),
            8 => self.settings_automation(),
            7 => self.settings_windows(),
            super::openers::PAGE => self.settings_openers(),
            _ => self.settings_about(),
        }
    }

    fn settings_automation(&mut self) {
        self.settings_scripts();
        self.settings_tidy();
    }

    /// Changes a setting and saves it.
    pub fn set(&mut self, f: impl FnOnce(&mut Config)) {
        f(&mut self.cfg);
        self.changed();
    }

    /// A setting that is on or off, and what has to be done again after it changed.
    pub fn flag(&mut self, label: &str, note: &str, get: fn(&mut Config) -> &mut bool, after: fn(&mut App)) {
        let on = *get(&mut self.cfg);
        self.f_switch(label, note, on, move |app| {
            app.set(|c| *get(c) = !on);
            after(app);
        });
    }

    /// A list of parts that can be put in order and left out: first the ones that are shown, then
    /// the others.
    fn f_parts<T: Clone + PartialEq + 'static>(&mut self, all: Vec<(T, &str, char)>, get: fn(&mut Config) -> &mut Vec<T>) {
        let on = get(&mut self.cfg).clone();
        let find = |t: &T| all.iter().find(|a| a.0 == *t);
        let shown: Vec<&(T, &str, char)> = on.iter().filter_map(find).collect();
        let hidden = all.iter().filter(|a| !on.contains(&a.0));
        let rows: Vec<(T, String, char, bool)> = shown.iter().map(|a| (**a).clone()).map(|a| (a.0, a.1.to_string(), a.2, true)).chain(hidden.map(|a| (a.0.clone(), a.1.to_string(), a.2, false))).collect();
        let list: Vec<(String, char, End)> = rows.iter().map(|r| (r.1.clone(), r.2, End::Switch(r.3))).collect();
        let ids: Vec<T> = rows.into_iter().map(|r| r.0).collect();
        let (ids2, n) = (ids.clone(), shown.len());
        self.f_order(
            &list,
            move |app, from, to| {
                // What is hidden has no place in the order.
                if from < n {
                    app.set(|c| {
                        let mut v = ids[..n].to_vec();
                        let t = v.remove(from);
                        v.insert(to.min(n - 1), t);
                        *get(c) = v;
                    });
                }
            },
            move |app, i| {
                app.set(|c| {
                    let v = get(c);
                    if i < n {
                        v.retain(|t| *t != ids2[i]);
                    } else {
                        v.push(ids2[i].clone());
                    }
                });
            },
        );
    }

    fn settings_general(&mut self) {
        self.f_head("Starting up");
        self.flag("Continue where I left off", "Opens the tabs from the last time", |c| &mut c.restore_tabs, |_| {});
        let start = self.names().title(&self.start_place());
        self.f_pick("New tabs start with", "Also where Alt+Home and the Home button lead", &start, |app| app.start_items());
        self.flag("Open folders from other programs in a tab", "Off gives each of them a window of its own", |c| &mut c.open_in_tab, |_| {});

        self.f_head("Programs");
        let name = |list: Vec<(&str, String)>, now: &str| list.into_iter().find(|t| t.1 == now).map_or(now.to_string(), |t| t.0.to_string());
        let now = name(terminals(), &self.cfg.terminal);
        self.f_pick("Terminal", "Opens in the current folder", &now, |app| {
            let mut out: Vec<Item> = terminals().into_iter().filter(|t| t.1.is_empty() || is_there(&t.1)).map(|(name, run)| Item::plain(name, move |app| app.set(|c| c.terminal = run.clone()))).collect();
            let old = app.cfg.terminal.clone();
            out.push(
                Item::plain("Another one\u{2026}", move |app| {
                    app.prompt("Terminal", glyph::TERMINAL, "The command that starts it. {dir} stands for the folder.", &old, "Use this", |app, s| app.set(|c| c.terminal = s));
                })
                .line(),
            );
            out
        });
        let now = name(editors(), &self.cfg.editor);
        self.f_pick("Text and code editor", "For \u{201c}Open in editor\u{201d}", &now, |_| {
            let mut out: Vec<Item> = editors().into_iter().filter(|t| t.1.is_empty() || is_there(&t.1)).map(|(name, run)| Item::plain(name, move |app| app.set(|c| c.editor = run.clone()))).collect();
            out.push(Item::plain("Another one\u{2026}", |app| app.pick_file("Choose a program", glyph::APPS, &["exe", "cmd", "bat"], |app, p| app.set(|c| c.editor = p.to_string_lossy().into_owned()))).line());
            out
        });

        self.f_head("Deleting");
        self.flag("Ask before deleting", "What is deleted goes to the Recycle Bin, and Ctrl+Z brings it back", |c| &mut c.confirm_delete, |_| {});

        self.f_head("Privacy");
        self.flag("Remember what I use", "Recent files, folders and programs, for better suggestions. It never leaves this PC.", |c| &mut c.remember, |app| app.read_home());
        let used = !(self.cfg.recent.is_empty() && self.cfg.visits.is_empty() && self.cfg.launches.is_empty() && self.cfg.sent.is_empty());
        if used {
            self.f_button("Forget what I used so far", "Windows has a list of recent files of its own, which stays", "Forget", Button::Plain, |app| {
                let old = app.cfg.clone();
                app.set(|c| {
                    c.recent.clear();
                    c.visits.clear();
                    c.launches.clear();
                    c.sent.clear();
                });
                app.read_home();
                app.toast_with(glyph::RECENT, "Forgotten.", "Undo", move |app| {
                    let old = old.clone();
                    app.set(|c| (c.recent, c.visits, c.launches, c.sent) = (old.recent, old.visits, old.launches, old.sent));
                    app.read_home();
                });
            });
        }

        self.f_head("All settings");
        self.f_button("Save a copy", "For another PC, or in case something goes wrong. Accounts aren\u{2019}t part of it.", "Export\u{2026}", Button::Plain, |app| {
            app.pick_folder("Save the settings in\u{2026}", glyph::EXPORT, |app, dir| app.export_settings(&dir));
        });
        self.f_button("Use a copy", "Takes the place of what is set now", "Import\u{2026}", Button::Plain, |app| {
            app.pick_file("Choose a settings file", glyph::IMPORT, &["json"], |app, p| app.import_settings(&p));
        });
        self.f_button("Look at the file itself", "It is plain text and can be changed with any editor", "Show it", Button::Plain, |app| {
            app.save_now();
            app.reveal(&Config::file());
        });
        self.f_button("Start over", "Pins, tags, notes, accounts and shortcuts stay", "Reset\u{2026}", Button::Danger, |app| {
            app.confirm("Reset the settings?", "Colours, layout and everything else on these pages go back to the way they were in the beginning. Pins, tags, notes, accounts and shortcuts stay.", "Reset", |app| {
                let mut c = app.cfg.clone();
                let old = std::mem::take(&mut c);
                let new = Config { custom_themes: old.custom_themes.clone(), keys: old.keys.clone(), welcomed: true, ..kept(&old, Config::default()) };
                app.use_config(new, "The settings are back to the way they were.");
            });
        });
    }

    fn start_items(&self) -> Vec<Item> {
        let names = self.names();
        let mut out = vec![Item::new("Home", glyph::HOME, |app| app.set(|c| c.start.clear())).on(self.cfg.start.is_empty())];
        for (n, p) in self.cfg.pins.iter().enumerate() {
            let place = Place::Folder(p.path.clone());
            let text = place.to_text();
            let i = Item::new(names.title(&place), names.glyph(&place), {
                let text = text.clone();
                move |app| app.set(|c| c.start = text.clone())
            })
            .on(self.cfg.start == text);
            out.push(if n == 0 { i.line() } else { i });
        }
        out.push(Item::new("Another folder\u{2026}", glyph::FOLDER, |app| app.pick_old_folder("New tabs start with\u{2026}", glyph::FOLDER, |app, p| app.set(|c| c.start = Place::Folder(p).to_text()))).line());
        out
    }

    fn export_settings(&mut self, dir: &Path) {
        // Where someone has been and who they are stays here.
        let c = Config { google_app: Default::default(), microsoft_app: Default::default(), github_app: Default::default(), tidy: self.cfg.tidy.iter().cloned().map(asleep).collect(), commands: Vec::new(), renames: Vec::new(), put_away: Vec::new(), servers: Vec::new(), recent: Vec::new(), sent: Vec::new(), visits: Default::default(), launches: Default::default(), accounts: Vec::new(), tabs: Vec::new(), window: Default::default(), ..self.cfg.clone() };
        let dir = dir.to_owned();
        self.work.slow(move |tx| {
            let to = fileops::free_name(&dir.join("Sift settings.json"));
            let result = store::write(&to, &c);
            tx.send(move |app| match result {
                Ok(()) => {
                    let name = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    app.toast_with(glyph::EXPORT, format!("Saved as \u{201c}{name}\u{201d}"), "Show", move |app| app.reveal(&to));
                }
                Err(e) => app.warn(fileops::Error::from(e).to_string()),
            });
        });
    }

    fn import_settings(&mut self, from: &Path) {
        let from = from.to_owned();
        let id = self.id();
        self.pending_import = Some(id);
        self.work.slow(move |tx| {
            let result = store::import(&from).map(|mut c| {
                // Another PC can have its programs in other places.
                for v in [&mut c.terminal, &mut c.editor] {
                    if !v.is_empty() && !is_there(v) {
                        v.clear();
                    }
                }
                c.apps.retain(|_, o| !Path::new(&o.id).is_absolute() || Path::new(&o.id).exists());
                c
            });
            tx.send(move |app| {
                if app.pending_import != Some(id) {
                    return;
                }
                app.pending_import = None;
                match result {
                    Ok(c) => app.offer_import(c),
                    Err(why) => app.warn(why),
                }
            });
        });
    }

    /// Settings from a file. What can start programs or move files is only taken after a question.
    fn offer_import(&mut self, mut c: Config) {
        let own = &self.cfg;
        let key = |t: &Tidied| super::run::path_key(&t.path);
        let scripts: Vec<Script> = std::mem::take(&mut c.scripts).into_iter().filter(|s| !own.scripts.contains(s)).collect();
        let tidy: Vec<Tidied> = std::mem::take(&mut c.tidy).into_iter().filter(|t| !own.tidy.iter().any(|o| key(o) == key(t))).map(asleep).collect();
        let strange = |v: &mut String, old: &str, known: Vec<(&str, String)>| match std::mem::take(v) {
            s if known.iter().any(|k| k.1 == s) => {
                *v = s;
                None
            }
            s => Some(s).filter(|s| s != old),
        };
        let terminal = strange(&mut c.terminal, &own.terminal, terminals());
        let editor = strange(&mut c.editor, &own.editor, editors());
        // Every program here is started with files later on, whatever it is.
        let (apps, plain): (BTreeMap<String, Opener>, _) = std::mem::take(&mut c.apps).into_iter().partition(|(k, o)| !o.id.is_empty() && o.id != SIFT && own.apps.get(k) != Some(o));
        c.apps = plain;
        c.apps.extend(own.apps.iter().filter(|a| apps.contains_key(a.0)).map(|a| (a.0.clone(), a.1.clone())));
        let mut facts: Vec<(&str, String)> = Vec::new();
        if !scripts.is_empty() {
            facts.push(("Scripts", scripts.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")));
        }
        if !tidy.is_empty() {
            facts.push(("Tidy-up rules", tidy.iter().map(|t| super::jobs::name_of(&t.path)).collect::<Vec<_>>().join(", ")));
        }
        facts.extend(terminal.clone().map(|t| ("Terminal", t)));
        facts.extend(editor.clone().map(|e| ("Editor", e)));
        if !apps.is_empty() {
            // A path says more about a program than the name that somebody gave it.
            let mut names: Vec<&str> = apps.values().map(|o| if Path::new(&o.id).is_absolute() { &*o.id } else { &*o.name }).collect();
            names.sort_unstable();
            names.dedup();
            facts.push(("Default apps", names.join(", ")));
        }
        if facts.is_empty() {
            return self.apply_import(c);
        }
        let all = {
            let mut c = c.clone();
            (c.scripts, c.tidy) = (scripts, tidy);
            c.terminal = terminal.unwrap_or(c.terminal);
            c.editor = editor.unwrap_or(c.editor);
            c.apps.extend(apps);
            c
        };
        self.open_dialog(
            Dialog::new("Take these too?", glyph::IMPORT, move |app| {
                app.f_note("This file also holds things that can start programs or move files. Take them only when it is your own, or from somebody you trust.");
                app.f_gap(6.0);
                app.f_card();
                for (name, what) in &facts {
                    app.f_fact(name, what, None);
                }
                app.f_end();
                app.f_gap(6.0);
                app.f_note("Rules don\u{2019}t work by themselves until you say so.");
            })
            .ok("Take everything", move |app| app.apply_import(all.clone()))
            .other("Only the settings", move |app| app.apply_import(c.clone())),
        );
    }

    fn apply_import(&mut self, c: Config) {
        let old = &self.cfg;
        // A file from somebody else has none of these, and that is no reason to lose the own ones.
        fn or<T: Clone + Default + PartialEq>(new: &T, old: &T) -> T {
            if *new == T::default() { old.clone() } else { new.clone() }
        }
        let new = Config {
            google_app: old.google_app.clone(),
            microsoft_app: old.microsoft_app.clone(),
            github_app: old.github_app.clone(),
            pins: or(&c.pins, &old.pins),
            keys: or(&c.keys, &old.keys),
            custom_themes: or(&c.custom_themes, &old.custom_themes),
            tag_names: or(&c.tag_names, &old.tag_names),
            tags: or(&c.tags, &old.tags),
            folder_colors: or(&c.folder_colors, &old.folder_colors),
            notes: or(&c.notes, &old.notes),
            searches: or(&c.searches, &old.searches),
            workspaces: or(&c.workspaces, &old.workspaces),
            shelf: or(&c.shelf, &old.shelf),
            servers: old.servers.clone(),
            terminal: or(&c.terminal, &old.terminal),
            editor: or(&c.editor, &old.editor),
            apps: or(&c.apps, &old.apps),
            scripts: old.scripts.iter().chain(&c.scripts).cloned().collect(),
            commands: old.commands.clone(),
            renames: old.renames.clone(),
            tidy: old.tidy.iter().chain(&c.tidy).cloned().collect(),
            tidy_by: old.tidy_by.clone(),
            put_away: old.put_away.clone(),
            recent: old.recent.clone(),
            sent: old.sent.clone(),
            visits: old.visits.clone(),
            launches: old.launches.clone(),
            accounts: old.accounts.clone(),
            tabs: old.tabs.clone(),
            active_tab: old.active_tab,
            window: old.window.clone(),
            pins_ready: true,
            ..c
        };
        self.use_config(new, "The settings from that file are in use now.");
    }

    /// Puts other settings to use, with a way back.
    fn use_config(&mut self, new: Config, said: &str) {
        let old = std::mem::replace(&mut self.cfg, new);
        self.config_replaced();
        self.toast_with(glyph::SETTINGS, said, "Undo", move |app| {
            app.cfg = old.clone();
            app.config_replaced();
        });
    }
    fn config_replaced(&mut self) {
        self.pending_import = None;
        self.keys = Keymap::new(&self.cfg.keys);
        self.restyle();
        self.views_changed();
        self.reload_all();
        self.keeper.again(self.ui.now);
        self.changed();
    }

    /// Shows lists that have no view of their own the way the settings say.
    pub fn views_changed(&mut self) {
        let App { tabs, cfg, .. } = self;
        for p in tabs.iter_mut().flat_map(super::Tab::lists_mut).filter(|p| !p.place.is_page()) {
            p.use_view(cfg);
            p.arrange(cfg);
        }
    }

    fn settings_layout(&mut self) {
        self.f_head("Toolbar");
        if !self.f_skip(&["buttons order add remove address search"]) {
            let rows: Vec<(String, char, End)> = self
                .cfg
                .toolbar
                .iter()
                .map(|t| match t.as_str() {
                    "address" => ("Address".into(), glyph::FOLDER, End::Nothing),
                    "filter" => (Cmd::FindHere.title().into(), glyph::SEARCH, End::Remove),
                    t => Cmd::by_id(t).map_or((t.into(), ' ', End::Remove), |c| (c.title().trim_end_matches('\u{2026}').into(), c.icon(), End::Remove)),
                })
                .collect();
            self.f_order(
                &rows,
                |app, from, to| {
                    app.set(|c| {
                        let t = c.toolbar.remove(from);
                        c.toolbar.insert(to, t);
                    })
                },
                |app, i| {
                    app.set(|c| {
                        c.toolbar.remove(i);
                    })
                },
            );
        }
        self.f_pick("Add a button", "Everything Sift can do can have one. A right click on a button takes it away again.", "Choose\u{2026}", |app| app.tool_items());
        if self.cfg.toolbar != Config::default().toolbar {
            self.f_button("Go back to the usual buttons", "", "Reset", Button::Plain, |app| app.set(|c| c.toolbar = Config::default().toolbar));
        }

        self.f_head("Sidebar");
        self.flag("Show the sidebar", "", |c| &mut c.sidebar, |_| {});
        let right = self.cfg.sidebar_right;
        self.f_choice("Side", "", &["Left", "Right"], right as usize, |app, i| app.set(|c| c.sidebar_right = i == 1));
        if !self.f_skip(&["sections order drives cloud mail code tags smart folders workspaces pinned"]) {
            let icons = [glyph::PIN, glyph::DESKTOP, glyph::CLOUD, glyph::MAIL, glyph::CODE, glyph::TAG, glyph::FILTER, glyph::TILES];
            let all = super::side::SECTIONS.iter().zip(icons).map(|(s, ch)| (s.0.to_string(), s.1, ch)).collect();
            self.f_parts(all, |c| &mut c.sections);
        }

        self.f_head("Preview");
        let at = if !self.cfg.preview { 0 } else { 1 + self.cfg.preview_below as usize };
        self.f_choice("Preview pane", "Shows what is in the selected file. Space shows it large, with or without the pane.", &["Off", "At the right", "Below"], at, |app, i| {
            app.set(|c| {
                c.preview = i > 0;
                if i > 0 {
                    c.preview_below = i == 2;
                }
            })
        });

        self.f_head("Start page");
        if !self.f_skip(&["home parts order quick access to do recent files drives accounts"]) {
            let all = super::home::PARTS.iter().map(|p| (p.0.to_string(), p.1, p.2)).collect();
            self.f_parts(all, |c| &mut c.home);
        }

        self.f_head("Bars");
        self.flag("Status bar", "Number of items, free space and quick view buttons at the bottom", |c| &mut c.status, |_| {});
        self.flag("Action bar", "Appears over the list when files are selected", |c| &mut c.action_bar, |_| {});
        self.flag("Shelf", "Collects files from different folders, to move or copy them together", |c| &mut c.show_shelf, App::look_at_shelf);
        self.flag("Offer the shelf while dragging", "A place at the bottom to drop files on while the shelf is closed", |c| &mut c.shelf_hint, |_| {});
    }

    fn settings_files(&mut self) {
        self.f_head("What is shown");
        self.flag("Hidden files", "", |c| &mut c.show_hidden, App::rearrange);
        self.flag("Protected system files", "Windows needs these, so they are best left alone", |c| &mut c.show_system, App::rearrange);
        self.flag("File extensions", "The part after the dot, such as .txt", |c| &mut c.show_ext, |_| {});
        self.flag("Sizes of folders", "", |c| &mut c.folder_sizes, App::reload_all);
        self.flag("Notes on folders", "Above the files of a folder that has one", |c| &mut c.show_notes, |_| {});
        self.flag("Git status", "Marks what changed in a repository, and shows its branch at the bottom", |c| &mut c.git, App::git_setting);
        self.flag("Friendly dates", "\u{201c}Yesterday 14:05\u{201d} in place of the date", |c| &mut c.friendly_dates, |_| {});

        self.f_head("Columns");
        if !self.f_skip(&["details list order modified type size created extension tags git"]) {
            let icon = |c: Column| match c {
                Column::Modified => glyph::CLOCK,
                Column::Type => glyph::DOCUMENT,
                Column::Size => glyph::CHART,
                Column::Created => glyph::CALENDAR,
                Column::Ext => glyph::TEXT,
                Column::Tags => glyph::TAG,
                _ => glyph::BRANCH,
            };
            self.f_parts(Column::CHOICES.map(|c| (c, c.title(), icon(c))).to_vec(), |c| &mut c.columns);
        }

        self.f_head("How folders look");
        const MODES: [Mode; 3] = [Mode::Details, Mode::Tiles, Mode::Grid];
        let at = if self.cfg.in_columns { 3 } else { MODES.iter().position(|m| *m == self.cfg.default_view.mode).unwrap_or(0) };
        self.f_choice("View", "For folders without a view of their own. In columns, each folder opens beside the one it is in.", &["Details", "Tiles", "Grid", "Columns"], at, |app, i| {
            app.cfg.in_columns = i == 3;
            app.tabs.iter_mut().flat_map(super::Tab::lists_mut).for_each(|p| p.columns = i == 3);
            app.set_default_view(|v| v.mode = MODES.get(i).copied().unwrap_or(v.mode));
        });
        const SORTS: [Column; 5] = [Column::Name, Column::Modified, Column::Created, Column::Type, Column::Size];
        let sort = self.cfg.default_view.sort;
        self.f_pick("Sort by", "", sort.title(), move |_| SORTS.map(|s| Item::plain(s.title(), move |app| app.set_default_view(|v| (v.sort, v.down) = (s, matches!(s, Column::Modified | Column::Created | Column::Size)))).on(s == sort)).to_vec());
        const GROUPS: [(Group, &str); 5] = [(Group::None, "Not at all"), (Group::Type, "Type"), (Group::Date, "Date"), (Group::Size, "Size"), (Group::Letter, "First letter")];
        let group = self.cfg.default_view.group;
        self.f_pick("Group by", "", GROUPS.iter().find(|g| g.0 == group).map_or("", |g| g.1), move |_| GROUPS.map(|(g, name)| Item::plain(name, move |app| app.set_default_view(|v| v.group = g)).on(g == group)).to_vec());
        self.flag("Folders before files", "", |c| &mut c.folders_first, App::rearrange);
        self.flag("Pictures as a grid", "In folders that are mostly pictures or videos", |c| &mut c.auto_view, App::views_changed);
        let n = self.cfg.views.len();
        if n > 0 {
            let note = format!("{} remembered", fmt::plural(n as u64, "folder has a view that is", "folders have a view that is"));
            self.f_button("Folders with a view of their own", &note, "Forget them", Button::Plain, |app| {
                let old = std::mem::take(&mut app.cfg.views);
                app.views_changed();
                app.changed();
                app.toast_with(glyph::GRID, "All folders look the same again.", "Undo", move |app| {
                    app.cfg.views = old.clone();
                    app.views_changed();
                    app.changed();
                });
            });
        }

        self.f_head("Opening and selecting");
        self.flag("Open with a single click", "Hold Ctrl or Shift to select", |c| &mut c.single_click, |_| {});
        self.flag("Boxes to tick", "For selecting without the keyboard", |c| &mut c.checkboxes, |_| {});
        let at = (self.cfg.typing == Typing::Jump) as usize;
        self.f_choice("Typing letters in a list", "", &["Filters it", "Jumps to a name"], at, |app, i| app.set(|c| c.typing = if i == 1 { Typing::Jump } else { Typing::Filter }));
    }

    fn set_default_view(&mut self, f: impl FnOnce(&mut View)) {
        f(&mut self.cfg.default_view);
        self.views_changed();
        self.changed();
    }

    fn settings_search(&mut self) {
        if self.form.seek.is_empty() {
            self.f_note("Sift keeps a list of the names of all files on this PC, so that searching takes no time. The list stays on this PC, and only what changed is looked at again.");
        }
        self.f_head("The list");
        if self.index.facts.is_none() && !self.index.asked {
            self.index.asked = true;
            let open = self.index.open.clone();
            self.work.run(
                move || {
                    let ix = open.get();
                    let bytes = std::fs::read_dir(index_dir()).into_iter().flatten().flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum();
                    IndexFacts { entries: ix.len() as u64, updated: ix.updated(), bytes }
                },
                |app, f| app.index.facts = Some(f),
            );
        }
        let busy = self.index.is_busy();
        match self.index.facts {
            Some(f) if f.entries > 0 => {
                self.f_fact("Files and folders", &fmt::count(f.entries), None);
                let ago = super::home::ago(fmt::from_unix(f.updated), fmt::today());
                self.f_fact("Last looked", if busy { "Looking right now" } else { &ago }, None);
                self.f_fact("Room it takes", &fmt::size(f.bytes), None);
            }
            Some(_) if !busy => self.f_fact("Files and folders", "None yet", None),
            _ if self.index.seen > 0 => self.f_fact("Files and folders", &format!("{} so far", fmt::count(self.index.seen)), None),
            _ => self.f_fact("Files and folders", "\u{2026}", None),
        }
        if let Some(why) = self.index.problem.clone().filter(|_| !busy) {
            let bad = self.ui.t.bad;
            self.f_fact("Last update", &format!("It didn\u{2019}t work. {why}"), Some(bad));
        }
        self.f_button("Bring it up to date", "This also happens by itself, every half hour and when you search", if busy { "Working\u{2026}" } else { "Update" }, Button::Plain, |app| app.update_index());
        self.f_button("Make it again", "In case something is missing. Takes about a minute.", "Start", Button::Plain, |app| {
            app.index.open.shut();
            let _ = std::fs::remove_dir_all(index_dir());
            app.index.facts = None;
            app.index.asked = true;
            app.update_index();
        });

        self.f_head("Where to look");
        let drives: Vec<(PathBuf, String, bool)> = self.world.drives.iter().filter(|d| matches!(d.kind, DriveKind::Fixed | DriveKind::Removable)).map(|d| (d.root.clone(), d.title(), d.kind == DriveKind::Fixed)).collect();
        let fixed: Vec<String> = drives.iter().filter(|d| d.2).map(|d| d.0.to_string_lossy().into_owned()).collect();
        for (root, title, _) in &drives {
            let root = root.to_string_lossy().into_owned();
            let own = self.cfg.index_drives.clone();
            let now: Vec<String> = if own.is_empty() { fixed.clone() } else { own };
            let on = now.contains(&root);
            let fixed = fixed.clone();
            self.f_switch(title, "", on, move |app| {
                let mut v = now.clone();
                if on {
                    v.retain(|d| *d != root);
                } else {
                    v.push(root.clone());
                    v.sort();
                }
                // Looking at the usual ones doesn't have to be written down, and neither at none.
                app.set(|c| c.index_drives = if v == fixed || v.is_empty() { Vec::new() } else { v });
                app.update_index();
            });
        }

        self.f_head("Folders to leave out");
        // For whoever lists the settings, a folder is none.
        let skipped = if self.form.listen.is_some() { Vec::new() } else { self.cfg.index_skip.clone() };
        for (i, p) in skipped.into_iter().enumerate() {
            self.f_button(&p, "", "Remove", Button::Plain, move |app| {
                app.set(|c| {
                    c.index_skip.remove(i);
                });
                app.update_index();
            });
        }
        self.f_button("Leave out a folder", "Along with everything in it. Temporary files of Windows are left out already.", "Choose\u{2026}", Button::Plain, |app| {
            app.pick_old_folder("Leave this folder out of searches", glyph::HIDE, |app, p| {
                let p = p.to_string_lossy().into_owned();
                app.set(|c| {
                    c.index_skip.retain(|q| !q.eq_ignore_ascii_case(&p));
                    c.index_skip.push(p);
                });
                app.update_index();
            });
        });
    }

    fn settings_about(&mut self) {
        if self.form.seek.is_empty() {
            self.f_gap(10.0);
            let r = self.form.take(56.0);
            super::side::draw_mark(&mut self.ui, Rect::new(r.x, r.y + 2.0, 48.0, 48.0));
            let (title, small, c1, c3) = (self.ui.f.title, self.ui.f.small, self.ui.t.text, self.ui.t.text3);
            self.ui.c.text("Sift", Rect::new(r.x + 64.0, r.y + 4.0, r.w - 64.0, 24.0), title, Align::Left, c1);
            self.ui.c.text(concat!("Version ", env!("CARGO_PKG_VERSION")), Rect::new(r.x + 64.0, r.y + 28.0, r.w - 64.0, 18.0), small, Align::Left, c3);
        }
        self.f_head("Right now");
        let (bytes, exe) = (crate::sys::memory(), std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
        self.f_fact("Memory in use", &fmt::size(bytes), None);
        self.f_fact("Program", &exe, None);
        self.f_fact("Settings", &Config::dir().to_string_lossy(), None);
        self.f_fact("Search list", &index_dir().to_string_lossy(), None);

        self.f_head("Help");
        self.f_button("Keyboard shortcuts", "Everything can be done without a mouse", "Show them", Button::Plain, |app| app.open_settings(6));
        self.f_button("First steps", "The card on the start page with the first things to try", "Show it again", Button::Plain, |app| {
            app.set(|c| c.welcomed = false);
            app.go(Place::Home);
        });
        self.f_button("Source code", "Anyone may read it, change it and help", "Open GitHub", Button::Plain, |app| app.open_page("https://github.com/Git-Aarya/Sift"));
        self.f_button("Licence", "Free for everything that isn\u{2019}t commercial", "Read it", Button::Plain, |app| app.open_page("https://polyformproject.org/licenses/noncommercial/1.0.0"));
        if let Some(look) = crate::sys::errors::look() {
            self.work.run(look, |_, ()| {});
        }
        if crate::sys::errors::any() {
            self.f_button("Problems", "What went wrong in Sift is written down here, and goes nowhere else", "Show the file", Button::Plain, |app| app.reveal(&crate::sys::errors::file()));
        }
        self.f_button("Work of others", "Sift is built with free software by many people", "Licences", Button::Plain, |app| app.tell("Licences", LICENCES));
    }
}

/// Rules that wait until somebody turns them on again.
fn asleep(t: Tidied) -> Tidied {
    Tidied { auto: false, ..t }
}

/// What a person made or collected, which a reset doesn't touch.
fn kept(old: &Config, new: Config) -> Config {
    let old = old.clone();
    Config {
        pins: old.pins,
        pins_ready: old.pins_ready,
        tags: old.tags,
        tag_names: old.tag_names,
        folder_colors: old.folder_colors,
        notes: old.notes,
        searches: old.searches,
        servers: old.servers,
        workspaces: old.workspaces,
        scripts: old.scripts,
        commands: old.commands,
        renames: old.renames,
        tidy: old.tidy,
        tidy_by: old.tidy_by,
        put_away: old.put_away,
        visits: old.visits,
        launches: old.launches,
        recent: old.recent,
        sent: old.sent,
        shelf: old.shelf,
        accounts: old.accounts,
        google_app: old.google_app,
        microsoft_app: old.microsoft_app,
        github_app: old.github_app,
        tabs: old.tabs,
        active_tab: old.active_tab,
        window: old.window,
        ..new
    }
}

/// Terminals people are likely to have, with the command that starts them in a folder.
fn terminals() -> Vec<(&'static str, String)> {
    let files = std::env::var("ProgramFiles").unwrap_or_default();
    vec![
        ("Automatic", String::new()),
        ("Windows Terminal", "wt.exe -d {dir}".into()),
        ("PowerShell 7", "pwsh.exe -NoExit".into()),
        ("Windows PowerShell", "powershell.exe -NoExit".into()),
        ("Command Prompt", "cmd.exe".into()),
        ("Git Bash", format!("\"{files}\\Git\\git-bash.exe\"")),
    ]
}

fn editors() -> Vec<(&'static str, String)> {
    let v = |k: &str| std::env::var(k).unwrap_or_default();
    vec![
        ("Automatic", String::new()),
        ("Visual Studio Code", format!("{}\\Programs\\Microsoft VS Code\\Code.exe", v("LOCALAPPDATA"))),
        ("Cursor", format!("{}\\Programs\\cursor\\Cursor.exe", v("LOCALAPPDATA"))),
        ("Notepad++", format!("{}\\Notepad++\\notepad++.exe", v("ProgramFiles"))),
        ("Sublime Text", format!("{}\\Sublime Text\\sublime_text.exe", v("ProgramFiles"))),
        ("Notepad", "notepad.exe".into()),
    ]
}

/// Whether a program can be started from here.
fn is_there(command: &str) -> bool {
    let (program, _) = super::ops::split_command(command);
    let p = Path::new(program);
    if p.is_absolute() {
        return p.exists();
    }
    let store = std::env::var_os("LOCALAPPDATA").map(|l| Path::new(&l).join("Microsoft\\WindowsApps"));
    let paths = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&paths).chain(store).any(|d| std::fs::symlink_metadata(d.join(p)).is_ok())
}

/// What other people made, and on which terms.
const LICENCES: &str = include_str!("../../THIRD-PARTY.txt");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::stage::Stage;
    use crate::config::Pin;

    #[test]
    fn reset_supersedes_pending_import() {
        let mut s = Stage::new("settings-replaced", &[]);
        let file = s.1.join("copy.json");
        std::fs::write(&file, r#"{"theme_mode":"light","toolbar":[],"zoom":1.5}"#).unwrap();
        s.0.import_settings(&file);
        s.0.use_config(Config::default(), "Reset");
        s.settle();
        assert_eq!(s.0.cfg.zoom, 1.0);
    }

    #[test]
    fn arrow_keys_turn_the_pages() {
        let mut s = Stage::new("settings-pages", &[]);
        s.0.open_settings(0);
        s.frame();
        s.keys("Tab Tab Down");
        assert_eq!(s.0.here().place, Place::Settings(1));
        s.keys("Down Down Up");
        assert_eq!(s.0.here().place, Place::Settings(2));
        // One more leaves the names of the pages for what is on this one.
        s.keys("Tab");
        let on = s.0.ui.focus;
        assert!(matches!(on, Wid::Act(i) if !s.0.form.pages.contains(&i)), "{on:?}");
        s.keys("Shift+Tab Up Up Up");
        assert_eq!(s.0.here().place, Place::Settings(0));
    }

    #[test]
    fn export_leaves_account_setup_here() {
        let mut s = Stage::new("settings-export", &[]);
        s.0.cfg.google_app.client_id = "local".into();
        s.0.cfg.zoom = 1.5;
        s.0.export_settings(&s.1);
        s.settle();
        let copy = store::import(&s.1.join("Sift settings.json")).unwrap();
        assert_eq!((copy.google_app, copy.zoom), (Default::default(), 1.5));
    }

    #[test]
    fn what_can_start_programs_is_taken_after_a_question() {
        let mut s = Stage::new("settings-trust", &[]);
        let script = |n: &str| Script { name: n.into(), text: "echo".into(), ..Default::default() };
        s.0.cfg.scripts = vec![script("Mine"), script("Backup")];
        s.0.cfg.tidy = vec![Tidied { path: "C:\\Inbox".into(), auto: true, ..Default::default() }];
        s.0.cfg.terminal = "strange.exe -x".into();
        s.0.cfg.editor = "cmd.exe /k edit".into();
        let there = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        let app = |id: &str| Opener { name: "Photos".into(), id: id.into() };
        s.0.cfg.apps = [("image", app(&there)), ("video", app("C:\\no\\such.exe")), (".gif", app("Photos!App")), (".png", Opener::default()), ("pdf", app("Same!App"))].map(|a| (a.0.to_string(), a.1)).into();
        s.0.export_settings(&s.1.clone());
        let file = s.1.join("Sift settings.json");
        s.until(|_| file.is_file());
        s.settle();
        // The same PC has all of it already.
        s.0.import_settings(&file);
        s.settle();
        assert!(s.0.dialogs.is_empty());
        assert_eq!((s.0.cfg.scripts.len(), s.0.cfg.tidy.len(), s.0.cfg.tidy[0].auto), (2, 1, true));
        // Another one is asked, and nothing happens before the answer.
        let mut new = Config { zoom: 1.25, scripts: vec![script("Backup")], ..Default::default() };
        new.apps = [(".gif", app("Own!App")), ("pdf", app("Same!App"))].map(|a| (a.0.to_string(), a.1)).into();
        new.keys = s.0.cfg.keys.clone();
        for all in [false, true] {
            s.0.cfg = new.clone();
            s.0.import_settings(&file);
            s.until(|a| !a.dialogs.is_empty());
            assert_eq!(s.0.cfg.zoom, 1.25);
            if all { s.0.accept_dialog() } else { s.0.dialog_other() }
            s.settle();
            let c = &s.0.cfg;
            assert_eq!(c.zoom, 1.0);
            assert_eq!((c.scripts.len(), c.tidy.len()), if all { (2, 1) } else { (1, 0) });
            assert_eq!((c.terminal.as_str(), c.editor.as_str()), if all { ("", "cmd.exe /k edit") } else { ("", "") }, "one that isn't here is no use");
            assert!(c.tidy.iter().all(|t| !t.auto));
            let apps: Vec<(&str, &str)> = c.apps.iter().map(|(k, o)| (k.as_str(), o.id.as_str())).collect();
            assert_eq!(apps, if all { vec![(".gif", "Photos!App"), (".png", ""), ("image", &there), ("pdf", "Same!App")] } else { vec![(".gif", "Own!App"), (".png", ""), ("pdf", "Same!App")] });
        }
    }

    #[test]
    fn partial_import_keeps_local_setup() {
        let mut s = Stage::new("settings-import", &[]);
        s.0.cfg.microsoft_app.client_id = "local".into();
        s.0.cfg.keys.insert("Copy".into(), "Ctrl+T".into());
        s.0.cfg.pins = vec![Pin { path: s.1.clone(), name: "Test".into() }];
        s.0.cfg.custom_themes.push(s.0.cfg.palette(false));
        let file = s.1.join("copy.json");
        std::fs::write(&file, r#"{"theme_mode":"light","toolbar":["address"],"zoom":1.5}"#).unwrap();
        s.0.import_settings(&file);
        s.settle();
        let c = &s.0.cfg;
        assert_eq!(c.zoom, 1.5);
        assert_eq!(c.microsoft_app.client_id, "local");
        assert_eq!((c.pins.len(), c.keys.len(), c.custom_themes.len()), (1, 1, 1));
    }

    #[test]
    fn a_reset_keeps_what_people_made() {
        let old = Config { pins: vec![Pin { path: "C:\\A".into(), name: String::new() }], zoom: 1.5, scripts: vec![Default::default()], commands: vec!["echo test".into()], ..Default::default() };
        let new = kept(&old, Config::default());
        assert_eq!((new.pins.len(), new.zoom), (1, 1.0));
        assert_eq!((new.scripts, new.commands), (old.scripts, old.commands));
    }

    #[test]
    fn programs_that_come_with_windows_are_found() {
        assert!(is_there("cmd.exe") && is_there("powershell.exe -NoExit"));
        assert!(!is_there("there-is-no-such-program.exe {dir}"));
        assert!(!is_there("\"C:\\no such folder\\x.exe\" -a"));
    }
}
