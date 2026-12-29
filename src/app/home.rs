//! The start page: the folders, files, drives and accounts someone is most likely after.

use std::path::{Path, PathBuf};

use connect::Service;
use gfx::{Align, Color, FxMap, Rect};

use super::menu::Item;
use super::page::{draw_art, GAP};
use super::place::{drive_glyph, phone_glyph, service_glyph, Place};
use super::run::path_key;
use super::thumbs::Want;
use super::{thumbs, App};
use crate::cmd::Cmd;
use crate::sys::fmt::{self, Ticks};
use crate::sys::kind::{self, Kind};
use crate::ui::{glyph, Button};

/// Every part of the page, with the name it has in the settings file.
pub const PARTS: [(&str, &str, char); 7] = [
    ("pins", "Quick access", glyph::PIN),
    ("todo", "To do", glyph::TASKS),
    ("recent", "Recent files", glyph::RECENT),
    ("often", "Folders you use most", glyph::FOLDER),
    ("drives", "Drives", glyph::DRIVE),
    ("accounts", "Accounts", glyph::CLOUD),
    ("workspaces", "Workspaces", glyph::TILES),
];

/// What the page shows that has to be looked up first.
#[derive(Default)]
pub struct Home {
    recent: Vec<(PathBuf, Ticks)>,
    often: Vec<PathBuf>,
    /// How large the pinned folders are.
    sizes: FxMap<PathBuf, u64>,
    request: u32,
    read: bool,
    /// How high the first steps came out the last time.
    welcome: f32,
    /// Whether the whole list of what is left to do is open.
    all_to_do: bool,
}

/// Services that can be connected, in the order they are offered.
const OFFERS: [(Service, &str, &str); 5] = [
    (Service::GoogleDrive, "Google Drive", "Files"),
    (Service::OneDrive, "OneDrive", "Files"),
    (Service::Gmail, "Gmail", "Attachments"),
    (Service::Outlook, "Outlook", "Attachments"),
    (Service::GitHub, "GitHub", "Projects and code"),
];

impl Home {
    /// Whether the page can be shown without gaps that fill a moment later.
    pub fn is_ready(&self) -> bool {
        self.read
    }
}

impl App {
    /// Looks up what the page shows. Only the first time does anything wait for it.
    pub fn read_home(&mut self) {
        let request = self.id();
        self.home.request = request;
        let all = self.cfg.remember;
        if !all {
            self.home.recent.clear();
            self.home.often.clear();
        }
        let own = self.cfg.recent.clone();
        let known = |k: &str| self.cfg.pins.iter().any(|p| path_key(&p.path) == k) || self.world.known.iter().any(|p| path_key(&p.1) == k) || self.world.drives.iter().any(|d| path_key(&d.root) == k);
        let mut often: Vec<(u32, &String)> = self.cfg.visits.iter().filter(|(k, v)| all && **v > 1 && !k.starts_with("\\\\") && !known(k)).map(|(k, v)| (*v, k)).collect();
        often.sort_by(|a, b| b.0.cmp(&a.0));
        let often: Vec<PathBuf> = often.into_iter().take(16).map(|v| PathBuf::from(v.1)).collect();
        let pins: Vec<PathBuf> = self.cfg.pins.iter().map(|p| p.path.clone()).collect();
        let index = self.index.open.clone();
        self.work.run(
            move || {
                let l = if all { super::load::recent(own, 60).list } else { Default::default() };
                let recent: Vec<(PathBuf, Ticks)> = (0..l.len().min(24)).map(|i| (l.path(i), l.entries[i].modified)).collect();
                let often: Vec<PathBuf> = often.into_iter().filter(|p| p.is_dir()).take(8).map(|p| crate::sys::list::real_name(&p)).collect();
                (recent, often)
            },
            move |app, (recent, often)| {
                if app.home.request != request {
                    return;
                }
                (app.home.recent, app.home.often) = (recent, often);
                app.home.read = true;
                app.home_ready();
            },
        );
        // Sizes come later: opening the index can take a moment.
        self.work.run(
            move || {
                let ix = index.get();
                pins.into_iter().filter_map(|p| Some((ix.find(&p).and_then(|i| ix.info(i))?.size, p))).map(|(s, p)| (p, s)).collect::<FxMap<PathBuf, u64>>()
            },
            move |app, sizes| {
                if app.home.request == request {
                    app.home.sizes = sizes;
                }
            },
        );
    }
    fn home_ready(&mut self) {
        for p in self.tabs.iter_mut().flat_map(|t| &mut t.panes).filter(|p| p.place == Place::Home) {
            p.state = super::pane::State::Ready;
        }
    }

    pub fn draw_home(&mut self) {
        self.greet();
        if !self.cfg.welcomed {
            self.welcome();
        }
        for id in self.cfg.home.clone() {
            match id.as_str() {
                "pins" => self.home_pins(),
                "todo" => self.home_to_do(),
                "recent" if self.cfg.remember => self.home_recent(),
                "often" if self.cfg.remember => self.home_often(),
                "drives" => self.home_drives(),
                "accounts" => self.home_accounts(),
                "workspaces" => self.home_workspaces(),
                _ => {}
            }
        }
        if self.cfg.home.is_empty() {
            self.f_gap(40.0);
            let r = self.form.take(40.0);
            let c = self.ui.t.text3;
            let f = self.ui.f.body;
            self.ui.c.text("Everything on this page is hidden. The button above brings it back.", r, f, Align::Center, c);
        }
    }

    fn greet(&mut self) {
        let now = fmt::now();
        let hello = match fmt::local(now).map_or(12, |l| l.wHour) {
            5..=11 => "Good morning",
            12..=17 => "Good afternoon",
            18..=23 => "Good evening",
            _ => "Hello",
        };
        let mut r = self.form.take(56.0);
        let edit = r.cut_right(34.0);
        let edit = Rect::new(edit.x, r.y + 4.0, 32.0, 32.0);
        let (huge, small, c1, c3) = (self.ui.f.huge, self.ui.f.small, self.ui.t.text, self.ui.t.text3);
        self.ui.c.text(hello, Rect::new(r.x, r.y, r.w, 34.0), huge, Align::Left, c1);
        self.ui.c.text(&fmt::long_day(now), Rect::new(r.x + 1.0, r.y + 36.0, r.w, 18.0), small, Align::Left, c3);
        let id = self.on_drop_down(edit, App::home_items);
        self.ui.icon_button(id, edit, glyph::EDIT, 14.0, "Choose what is on this page", true, false);
        self.ui.focus_ring(id, edit, 7.0);
    }

    /// Which parts the page has.
    pub fn home_items(&self) -> Vec<Item> {
        let mut out = vec![Item::heading("Show on this page")];
        for (id, title, _) in PARTS {
            let on = self.cfg.home.iter().any(|s| s == id);
            out.push(
                Item::plain(title, move |app| {
                    if on {
                        app.cfg.home.retain(|s| s != id);
                    } else {
                        app.cfg.home.push(id.into());
                    }
                    app.changed();
                })
                .on(on),
            );
        }
        out.push(Item::new("Change the order\u{2026}", glyph::SORT, |app| app.open_settings(2)).line());
        out
    }

    /// The heading of a part, with a way to all of it, and to move or hide it.
    fn part(&mut self, id: &'static str, title: &str, more: Option<(&str, Place)>) {
        self.f_gap(16.0);
        let mut r = self.form.take(34.0);
        let near = self.ui.mouse.is_some_and(|m| r.contains(m.0, m.1));
        let (f, small, c1, link) = (self.ui.f.strong, self.ui.f.small, self.ui.t.text, self.ui.t.link);
        let dots = r.cut_right(26.0).center(24.0, 24.0);
        let wid = self.on_drop_down(dots, move |app| app.part_items(id));
        let show = near || self.ui.focus == wid && self.ui.show_focus;
        if show {
            self.ui.icon_button(wid, dots, glyph::MORE, 13.0, "Move or hide", true, false);
        }
        self.ui.focus_ring(wid, dots, 6.0);
        if let Some((label, place)) = more {
            let w = self.ui.c.measure(label, small) + 12.0;
            let b = r.cut_right(w).center(w, 24.0);
            let id = self.on_place(place);
            self.ui.hit_with(id, b, crate::ui::Cursor::Hand, None);
            self.ui.wash(id, b, 6.0);
            self.ui.focus_ring(id, b, 6.0);
            self.ui.c.text(label, b, small, Align::Center, link);
        }
        self.ui.c.text(title, Rect::new(r.x + 1.0, r.y, r.w, r.h), f, Align::Left, c1);
        self.f_gap(2.0);
    }

    fn part_items(&self, id: &'static str) -> Vec<Item> {
        let at = self.cfg.home.iter().position(|s| s == id).unwrap_or(0);
        let step = |to: usize| {
            move |app: &mut App| {
                let s = app.cfg.home.remove(at);
                app.cfg.home.insert(to, s);
                app.changed();
            }
        };
        vec![
            Item::new("Move up", glyph::CHEVRON_UP, step(at.saturating_sub(1))).off(at == 0),
            Item::new("Move down", glyph::DOWN, step((at + 1).min(self.cfg.home.len().max(1) - 1))).off(at + 1 >= self.cfg.home.len()),
            Item::new("Hide", glyph::HIDE, move |app| {
                app.cfg.home.retain(|s| s != id);
                app.changed();
                app.toast_with(glyph::HIDE, "Hidden. The button at the top of the page brings it back.", "Undo", move |app| {
                    let at = at.min(app.cfg.home.len());
                    app.cfg.home.insert(at, id.into());
                    app.changed();
                });
            })
            .line(),
        ]
    }

    /// A symbol on a tinted square, for things that have no icon of their own.
    pub fn badge(&mut self, ch: char, r: Rect, tint: Color) {
        let ui = &mut self.ui;
        let b = r.center(34.0, 34.0);
        ui.c.round(b, 9.0, tint.a(if ui.t.dark { 0.20 } else { 0.12 }));
        ui.c.icon(ch, b, 16.0, tint);
    }

    /// Two lines of text beside an icon.
    fn two_lines(&mut self, title: &str, note: &str, r: Rect) {
        let (body, c1, c3) = (self.ui.f.body, self.ui.t.text, self.ui.t.text3);
        if note.is_empty() {
            self.ui.c.text(title, r, body, Align::Left, c1);
            return;
        }
        let y = r.cy() - 17.0;
        self.ui.c.text(title, Rect::new(r.x, y, r.w, 18.0), body, Align::Left, c1);
        self.ui.small(note, Rect::new(r.x, y + 18.0, r.w, 16.0), c3);
    }

    fn folder_tile(&mut self, path: &Path, title: &str, note: &str, r: Rect) {
        let id = self.on_place(Place::Folder(path.into()));
        self.tile(id, r, Some(&path.to_string_lossy()));
        if !self.ui.c.visible(r) {
            return;
        }
        let s = if r.h > 52.0 { 32.0 } else { 26.0 };
        self.file_art(path, true, 0, Rect::new(r.x + 12.0, r.y, s, r.h), s);
        self.two_lines(title, note, Rect::new(r.x + s + 23.0, r.y, r.w - s - 33.0, r.h));
    }

    fn home_pins(&mut self) {
        let pins = self.cfg.pins.clone();
        if pins.is_empty() {
            return;
        }
        self.part("pins", "Quick access", None);
        self.f_tiles(pins.len(), 172.0, 58.0, 4, |app, i, r| {
            let p = &pins[i];
            let title = if p.name.is_empty() { app.names().title(&Place::Folder(p.path.clone())) } else { p.name.clone() };
            let size = app.home.sizes.get(&p.path).map(|&s| fmt::size(s)).unwrap_or_default();
            app.folder_tile(&p.path, &title, &size, r);
        });
    }

    /// What is left to do in the notes on files and folders.
    fn home_to_do(&mut self) {
        const MOST: usize = 6;
        let mut list = self.all_to_do();
        if list.is_empty() {
            return;
        }
        let more = list.len().saturating_sub(MOST);
        self.part("todo", "To do", None);
        if !self.home.all_to_do {
            list.truncate(MOST);
        }
        self.draw_to_do(&list);
        if more > 0 && !self.home.all_to_do {
            self.f_link(&format!("Show {more} more"), |app| app.home.all_to_do = true);
        }
    }

    fn home_recent(&mut self) {
        let list = self.home.recent.clone();
        if list.is_empty() {
            return;
        }
        self.part("recent", "Recent files", Some(("See all", Place::Recent)));
        let today = fmt::today();
        self.f_tiles(list.len(), 146.0, 150.0, 2, |app, i, r| app.recent_tile(&list[i].0, list[i].1, today, r));
    }

    fn recent_tile(&mut self, path: &Path, at: Ticks, today: Ticks, r: Rect) {
        let (p, q) = (path.to_path_buf(), path.to_path_buf());
        let id = self.on(move |app| app.open_one(&p));
        self.on_menu(id, move |app| app.recent_items(&q));
        self.tile(id, r, Some(&path.to_string_lossy()));
        if !self.ui.c.visible(r) {
            return;
        }
        let well = Rect::new(r.x + 7.0, r.y + 7.0, r.w - 14.0, 90.0);
        let back = if self.ui.t.dark { self.ui.t.surface } else { self.ui.t.back };
        self.ui.c.round(well, 7.0, back);
        self.large_art(path, at, well.inset(8.0, 8.0));
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let ext = path.extension().map_or(0, |e| e.len() + 1);
        let (small, c1, c3) = (self.ui.f.small, self.ui.t.text, self.ui.t.text3);
        let text = Rect::new(r.x + 11.0, well.bottom() + 7.0, r.w - 22.0, 18.0);
        let tail = if ext < name.len() && ext < 9 { ext } else { 0 };
        self.ui.c.text_keep_end(&name, tail, text, small, c1);
        self.ui.small(&ago(at, today), text.offset(0.0, 18.0), c3);
    }

    /// A large picture of a file, or a large icon where there is none.
    pub fn large_art(&mut self, path: &Path, stamp: Ticks, r: Rect) {
        let App { ui, icons, thumbs, cfg, .. } = self;
        let ext = path.extension().map(|e| e.as_encoded_bytes()).unwrap_or_default();
        let k = kind::of(ext);
        let s = r.h.min(r.w).min(56.0);
        if let Some(want) = thumbs::want(k, ext, true, cfg.system_icons) {
            let area = if want == Want::Thumb { r } else { r.center(48.0, 48.0) };
            if let Some((art, v)) = thumbs.of(path, stamp, want, area.w.min(area.h) * ui.c.scale, ui.now) {
                if v < 0.5 {
                    icons.file(ui, r, s, k, ext, 1.0);
                }
                draw_art(ui, &art, v, area, k == Kind::Video, 1.0);
                return;
            }
        }
        icons.file(ui, r, s, k, ext, 1.0);
    }

    fn recent_items(&self, p: &Path) -> Vec<Item> {
        let (a, b, c, d) = (p.to_path_buf(), p.to_path_buf(), p.to_path_buf(), p.to_path_buf());
        let mut out = vec![
            Item::new("Open", glyph::OPEN, move |app| app.open_one(&a)),
            Item::new("Show in its folder", glyph::FOLDER, move |app| app.reveal(&b)),
            Item::new("Copy path", glyph::LINK, move |app| app.copy_said(&c.to_string_lossy(), "the path")).line(),
        ];
        if self.cfg.recent.iter().any(|r| r.path == p) {
            out.push(
                Item::new("Remove from this list", glyph::CLOSE, move |app| {
                    app.cfg.recent.retain(|r| r.path != d);
                    app.home.recent.retain(|r| r.0 != d);
                    app.changed();
                })
                .line(),
            );
        }
        out
    }

    fn home_often(&mut self) {
        let list = self.home.often.clone();
        if list.is_empty() {
            return;
        }
        self.part("often", "Folders you use most", None);
        self.f_tiles(list.len(), 224.0, 48.0, 2, |app, i, r| {
            let title = app.names().title(&Place::Folder(list[i].clone()));
            let up = list[i].parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            app.folder_tile(&list[i], &title, &up, r);
        });
    }

    fn home_drives(&mut self) {
        let (drives, phones) = (self.world.drives.clone(), self.world.phones.clone());
        if drives.is_empty() && phones.is_empty() {
            return;
        }
        self.part("drives", "Drives", None);
        self.f_tiles(drives.len() + phones.len(), 244.0, 82.0, 6, |app, i, r| {
            let Some(d) = drives.get(i) else {
                let p = &phones[i - drives.len()];
                let id = app.on_place(Place::phone(&p.id));
                app.tile(id, r, None);
                let link = app.ui.t.link;
                app.badge(phone_glyph(&p.name), Rect::new(r.x + 12.0, r.y, 34.0, r.h), link);
                return app.two_lines(&p.name, "On a cable", Rect::new(r.x + 57.0, r.y, r.w - 70.0, r.h));
            };
            let id = app.on_place(Place::Folder(d.root.clone()));
            app.tile(id, r, None);
            let link = app.ui.t.link;
            app.badge(drive_glyph(d.kind), Rect::new(r.x + 12.0, r.y + 11.0, 34.0, 34.0), link);
            let note = match d.room() {
                Some(free) => format!("{} free of {}", fmt::size(free), fmt::size(d.total)),
                None if d.total > 0 => fmt::size(d.total),
                None => "Nothing inside".into(),
            };
            app.two_lines(&d.title(), &note, Rect::new(r.x + 57.0, r.y + 10.0, r.w - 100.0, 36.0));
            if d.room().is_none() {
                return;
            }
            let used = d.used_part();
            let c = if used > 0.92 { app.ui.t.bad } else { link };
            app.ui.bar(Rect::new(r.x + 13.0, r.bottom() - 18.0, r.w - 26.0, 5.0), used, c);
            let b = Rect::new(r.right() - 38.0, r.y + 14.0, 28.0, 28.0);
            let id = app.on_place(Place::Space(d.root.clone()));
            app.ui.icon_button(id, b, glyph::CHART, 14.0, "See what\u{2019}s taking up space", true, false);
            app.ui.focus_ring(id, b, 7.0);
        });
    }

    fn home_accounts(&mut self) {
        let accounts = self.cfg.accounts.clone();
        let synced = self.world.synced.clone();
        let offers: Vec<_> = OFFERS.into_iter().filter(|o| !accounts.iter().any(|a| a.service == o.0)).collect();
        self.part("accounts", "Accounts", None);
        let (link, c3) = (self.ui.t.link, self.ui.t.text3);
        let (a, b) = (accounts.len(), accounts.len() + synced.len());
        self.f_tiles(b + offers.len(), 200.0, 56.0, 4, |app, i, r| {
            let text = Rect::new(r.x + 56.0, r.y, r.w - 64.0, r.h);
            if i < a {
                let acc = &accounts[i];
                let id = app.on_place(Place::Cloud { account: acc.id.clone(), trail: Vec::new() });
                app.tile(id, r, None);
                app.badge(service_glyph(acc.service), Rect::new(r.x + 11.0, r.y, 34.0, r.h), link);
                let what = service_name(acc.service);
                app.two_lines(acc.title(), &if acc.name.is_empty() { what.to_string() } else { format!("{what}, {}", acc.label) }, text);
            } else if i < b {
                let s = &synced[i - a];
                let id = app.on_place(Place::Folder(s.path.clone()));
                app.tile(id, r, Some(&s.path.to_string_lossy()));
                app.badge(glyph::CLOUD, Rect::new(r.x + 11.0, r.y, 34.0, r.h), link);
                app.two_lines(&s.name, "Synced to this PC", text);
            } else {
                let (service, name, what) = offers[i - b];
                let id = app.on(move |app| app.connect(service));
                app.tile(id, r, None);
                let g = app.ui.glow(id);
                app.badge(service_glyph(service), Rect::new(r.x + 11.0, r.y, 34.0, r.h), c3.mix(link, g));
                app.two_lines(&format!("Connect {name}"), what, text);
            }
        });
    }

    fn home_workspaces(&mut self) {
        let list = self.cfg.workspaces.clone();
        if list.is_empty() {
            return;
        }
        self.part("workspaces", "Workspaces", None);
        let link = self.ui.t.link;
        self.f_tiles(list.len(), 200.0, 56.0, 3, |app, i, r| {
            let id = app.on(move |app| app.open_workspace(i));
            app.tile(id, r, None);
            app.badge(glyph::TILES, Rect::new(r.x + 11.0, r.y, 34.0, r.h), link);
            app.two_lines(&list[i].name, &fmt::plural(list[i].tabs.len() as u64, "tab", "tabs"), Rect::new(r.x + 56.0, r.y, r.w - 64.0, r.h));
        });
    }

    /// The first steps, until someone has seen them.
    fn welcome(&mut self) {
        self.f_gap(14.0);
        let steps: [(char, &str, String, Cmd); 4] = [
            (glyph::PALETTE, "Make it yours", "Themes, colours, text size".into(), Cmd::Themes),
            (glyph::DESKTOP, "Use it for Win+E", "In place of File Explorer".into(), Cmd::Integrate),
            (glyph::CLOUD, "Connect accounts", "Drive, mail, GitHub".into(), Cmd::Accounts),
            (glyph::SEARCH, "Find anything", format!("Press {} anywhere", self.keys.label(Cmd::Search)), Cmd::Search),
        ];
        let at = self.form.at;
        let h = self.home.welcome.max(1.0);
        let card = Rect::new(at.x, at.y, at.w, h);
        let (accent, link, c1, c2) = (self.ui.t.accent, self.ui.t.link, self.ui.t.text, self.ui.t.text2);
        let radius = (self.ui.corner + 2.0).min(14.0);
        self.ui.c.round(card, radius, accent.a(if self.ui.t.dark { 0.16 } else { 0.07 }));
        self.ui.c.stroke(card, radius, link.a(0.35));
        self.form.at = Rect::new(at.x + 16.0, at.y + 14.0, at.w - 32.0, 0.0);
        let mut r = self.form.take(44.0);
        let w = self.ui.button_width("Got it", false);
        let b = r.cut_right(w).center(w, 30.0);
        let id = self.on(|app| {
            app.cfg.welcomed = true;
            app.changed();
        });
        self.ui.button(id, b, "Got it", None, Button::Plain, true);
        let (title, body) = (self.ui.f.title, self.ui.f.body);
        self.ui.c.text("Welcome to Sift", Rect::new(r.x, r.y - 2.0, r.w, 24.0), title, Align::Left, c1);
        self.ui.c.text("A few things worth a minute. All of them are in the settings as well.", Rect::new(r.x, r.y + 22.0, r.w, 18.0), body, Align::Left, c2);
        self.f_gap(12.0);
        // Four next to each other, or two and two, but never three and one.
        let w = self.form.at.w;
        let least = if w >= 4.0 * 186.0 { (w - 3.0 * GAP) * 0.25 - 1.0 } else if w >= 2.0 * 186.0 { (w - GAP) * 0.5 - 1.0 } else { w };
        self.f_tiles(4, least, 58.0, 4, |app, i, r| {
            let (ch, title, note, cmd) = &steps[i];
            let cmd = *cmd;
            let id = app.on(move |app| app.run(cmd));
            app.tile(id, r, None);
            app.badge(*ch, Rect::new(r.x + 11.0, r.y, 34.0, r.h), link);
            app.two_lines(title, note, Rect::new(r.x + 56.0, r.y, r.w - 64.0, r.h));
        });
        let used = self.form.at.y - at.y + 6.0;
        self.form.at = Rect::new(at.x, at.y + used, at.w, 0.0);
        if (used - self.home.welcome).abs() > 0.5 {
            self.home.welcome = used;
            self.ui.again = true;
        }
    }
}

pub fn service_name(s: Service) -> &'static str {
    match s {
        Service::GoogleDrive => "Google Drive",
        Service::OneDrive => "OneDrive",
        Service::Rclone => "rclone",
        Service::Gmail => "Gmail",
        Service::Outlook => "Outlook",
        Service::Imap => "Mail",
        Service::GitHub => "GitHub",
    }
}

/// "5 minutes ago" for what is recent, and otherwise the day.
pub fn ago(t: Ticks, today: Ticks) -> String {
    let secs = (fmt::now() - t) / fmt::SECOND;
    match secs {
        i64::MIN..=-1 => fmt::friendly_date(t, today),
        0..=59 => "Just now".into(),
        60..=3599 => format!("{} ago", fmt::plural((secs / 60) as u64, "minute", "minutes")),
        3600..=21_599 => format!("{} ago", fmt::plural((secs / 3600) as u64, "hour", "hours")),
        _ => fmt::friendly_date(t, today),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_home_omits_frequent_folders() {
        let mut s = crate::app::stage::Stage::new("home-private", &[]);
        s.0.cfg.visits.insert(path_key(&s.1), 10);
        s.0.cfg.remember = false;
        s.0.read_home();
        s.until(|a| a.home.read);
        assert!(s.0.home.often.is_empty());
    }

    #[test]
    fn home_refresh_during_a_read() {
        let mut s = crate::app::stage::Stage::new("home-busy", &[]);
        s.0.cfg.visits.insert(path_key(&s.1), 10);
        s.0.read_home();
        s.0.cfg.visits.clear();
        s.0.read_home();
        s.until(|a| a.home.read);
        assert!(s.0.home.often.is_empty());
    }

    #[test]
    fn times_are_said_the_short_way() {
        let (now, today) = (fmt::now(), fmt::today());
        assert_eq!(ago(now, today), "Just now");
        assert_eq!(ago(now - 61 * fmt::SECOND, today), "1 minute ago");
        assert_eq!(ago(now - 7300 * fmt::SECOND, today), "2 hours ago");
        assert!(!ago(now - 3 * fmt::DAY, today).contains("ago"));
    }
}
