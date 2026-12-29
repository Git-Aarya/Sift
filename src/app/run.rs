//! What each command does.

use std::path::{Path, PathBuf};

use gfx::Rect;

use super::dialog::Dialog;
use super::pane::State;
use super::place::Place;
use super::side::What;
use super::{Act, App, Focus, Rename, Tab};
use crate::cmd::{Cmd, Key};
use crate::config::{Column, Density, Mode, Pin, ThemeMode, View};
use crate::sys::drives::Known;
use crate::ui::theme::{presets, TAGS};
use crate::ui::{glyph, Field, Wid};

use super::menu::Item;

/// How a path is written as a key in the settings file.
pub fn path_key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

impl App {
    /// Runs a command from a button, so that menus open right below it.
    pub fn run_from(&mut self, c: Cmd, id: Wid) {
        if c == Cmd::NewMenu {
            self.find_new_kinds();
        }
        let from = self.ui.rect_of(id).unwrap_or_default();
        let items = match c {
            Cmd::NewMenu => self.new_items(),
            Cmd::SortMenu => self.sort_items(),
            Cmd::ViewMenu => self.view_items(),
            Cmd::ColumnMenu => self.column_items(),
            Cmd::TagMenu => self.tag_items(),
            Cmd::MoreMenu => self.file_items(),
            _ => return self.run(c),
        };
        self.open_menu(items, from, id);
    }

    /// Why a command can't do anything here, for people.
    pub fn missing(&self, c: Cmd) -> Option<&'static str> {
        use Cmd::*;
        let p = self.here();
        if c == LookInside {
            return (!p.only().is_some_and(|i| self.readable_archive(i))).then_some("Select one archive first");
        }
        if let Place::Archive { file, .. } = &p.place {
            if matches!(c, NewFolder | Paste | Rename | BulkRename | Delete | Erase) {
                if let Some(reason) = self.archive_limit(file) {
                    if reason != super::remote::ZIP_ONLY || c == Paste { return Some(reason); }
                }
            }
        }
        if p.picked.count == 0 {
            // These can be about the open folder too.
            let here = match c {
                CopyPath => p.place.folder().is_some() || matches!(p.place, Place::Archive { .. }),
                Extract | ExtractTo => return (!matches!(p.place, Place::Archive { .. })).then_some("Select an archive first"),
                Properties | WhoUses | EditFile | Pin | Unpin | TagMenu | FolderColor | WindowsMenu => p.place.folder().is_some(),
                // What the keyboard is on needn't be selected.
                Open | Rename => return p.cursor.is_none().then_some("Select a file first"),
                OpenBeside => true,
                c => !super::palette::needs_files(c),
            };
            return (!here).then_some("Select a file or folder first");
        }
        let disk = p.on_disk() || matches!(p.place, Place::Net(_));
        match c {
            Restore if p.place != Place::Bin => Some("Only things in the Recycle Bin can be restored"),
            Rename | BulkRename if !disk && !p.caps.rename => Some("Names can\u{2019}t be changed here"),
            MoveTo | MoveOther if !disk && !p.caps.delete => Some(if p.place == Place::Bin { "Restore it first" } else { "Things can only be copied from here" }),
            CopyPath if matches!(p.place, Place::Archive { .. }) => None,
            OpenWith | OpenAdmin | EditFile | Reveal | CopyPath | Duplicate | FolderFrom | Properties | WhoUses | Compress | CompressAs | ToPdf | ToGif | Wallpaper | Pin | Unpin | FolderColor | WindowsMenu if !disk => {
                Some(if p.place == Place::Bin { "Restore it first" } else { "Only for files on this PC. Copy it to a folder first." })
            }
            _ => None,
        }
    }

    pub fn run(&mut self, c: Cmd) {
        if let Some(why) = self.missing(c) {
            // The key for opening things is pressed for many reasons.
            return if c != Cmd::Open { self.toast(c.icon(), why) };
        }
        match c {
            Cmd::Back => self.go_back(false),
            Cmd::Forward => self.go_back(true),
            Cmd::Up => self.go_up(),
            Cmd::FocusSide => self.focus_side(),
            Cmd::Letters => self.toggle_letters(),
            Cmd::Refresh => {
                self.look_around();
                for id in self.tabs[self.tab].panes.iter().map(|p| p.id).collect::<Vec<_>>() {
                    self.read_again(id);
                }
            }
            Cmd::Home => self.go(Place::Home),
            Cmd::EditPath => self.edit_path(),
            Cmd::FindHere => match self.here().place {
                Place::Settings(_) => self.focus_field("find"),
                // There is nothing to filter on these.
                ref p if p.is_page() => self.open_palette(),
                _ => {
                    self.focus = Focus::Filter;
                    self.on_rows = false;
                    self.here_mut().filter.select_all();
                }
            },
            Cmd::Filters => self.open_filters(),
            Cmd::NewTab => {
                let p = self.start_place();
                self.add_tab(vec![p], true);
            }
            Cmd::TabList => self.open_tab_list(),
            Cmd::CloseTab => self.close_tab(self.tab),
            Cmd::ReopenTab => {
                if let Some(t) = self.closed.pop() {
                    let places: Vec<Place> = t.iter().filter_map(|s| Place::parse(s)).collect();
                    if !places.is_empty() {
                        self.add_tab(places, true);
                    }
                }
            }
            Cmd::NextTab => self.show_tab((self.tab + 1) % self.tabs.len()),
            Cmd::PrevTab => self.show_tab((self.tab + self.tabs.len() - 1) % self.tabs.len()),
            Cmd::DuplicateTab => self.duplicate_tab(self.tab),
            Cmd::CloseOthers => self.close_others(self.tab),
            Cmd::NewWindow => {
                let here = self.here().place.to_text();
                self.acts.push(Act::NewWindow(vec![here]));
            }
            Cmd::Split => self.toggle_split(None),
            Cmd::OtherPane => {
                let t = &mut self.tabs[self.tab];
                t.active = (t.active + 1) % t.panes.len();
                self.focus = Focus::Files;
            }

            Cmd::Open => self.open_chosen(),
            Cmd::OpenInTab => {
                for pos in self.here().chosen() {
                    if let Some(p) = self.enter(pos) {
                        self.add_tab(vec![p], false);
                    }
                }
            }
            Cmd::OpenBeside => {
                let p = self.here().chosen().first().and_then(|&c| self.enter(c));
                self.toggle_split(p);
            }
            Cmd::OpenWith => self.open_with(),
            Cmd::OpenAdmin => self.open_admin(),
            Cmd::EditFile => self.edit_file(),
            Cmd::Terminal => self.terminal(),
            Cmd::Reveal => {
                if let Some(p) = self.chosen_on_disk().first().cloned() {
                    self.reveal(&p);
                }
            }
            Cmd::InExplorer => self.in_explorer(),
            Cmd::Cut | Cmd::Copy => self.cut_or_copy(c == Cmd::Cut),
            Cmd::Paste => self.paste(),
            Cmd::PasteLink => self.paste_links(),
            Cmd::CopyPath => {
                let p = self.here();
                let paths = match &p.place {
                    Place::Archive { .. } if p.picked.count > 0 => p.chosen_paths(),
                    Place::Archive { file, inner } => vec![Place::path_in(file, super::place::archive_parts(inner).0)],
                    _ => self.paths_or_here(),
                };
                if !paths.is_empty() {
                    let what = if paths.len() == 1 { "the path" } else { "the paths" };
                    self.copy_said(&paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\r\n"), what);
                }
            }
            Cmd::CopyName => {
                let p = self.here();
                let names: Vec<_> = p.chosen().into_iter().map(|c| p.list.name(p.row(c)).into_owned()).collect();
                if !names.is_empty() {
                    self.copy_said(&names.join("\r\n"), if names.len() == 1 { "the name" } else { "the names" });
                }
            }
            Cmd::CopyOther | Cmd::MoveOther => self.to_other_side(c == Cmd::MoveOther),
            Cmd::Duplicate => self.duplicate(),
            Cmd::Rename => self.start_rename(),
            Cmd::Delete | Cmd::Erase => self.delete(c == Cmd::Erase),
            Cmd::Undo => self.undo_last(),
            Cmd::Redo => self.redo(),
            Cmd::NewFolder => self.make_folder(|_, _| {}),
            Cmd::NewFile => self.make_file("New text file.txt"),
            Cmd::FolderFrom => self.folder_from(),
            Cmd::Properties => self.properties(),
            Cmd::WhoUses => {
                let paths = self.paths_or_here();
                self.who_uses(paths);
            }
            Cmd::Hash => self.checksums(),

            Cmd::Compress => self.compress(),
            Cmd::CompressAs => self.compress_as(),
            Cmd::LookInside => {
                if let Some(i) = self.here().only() {
                    self.go(Place::Archive { file: self.here().path(i), inner: String::new() });
                }
            }
            Cmd::Extract => self.extract_here(),
            Cmd::ExtractTo => self.extract_to(),
            Cmd::Convert => self.convert(false),
            Cmd::Shrink => self.convert(true),
            Cmd::ToPdf | Cmd::ToGif => self.combine(c == Cmd::ToGif),
            Cmd::SplitPdf => self.split_pdf(),
            Cmd::MapDrive => self.map_drive(None),
            Cmd::RotateLeft | Cmd::RotateRight => self.rotate(c == Cmd::RotateLeft),
            Cmd::KeepHere => self.keep_synced(true),
            Cmd::FreeUp => self.keep_synced(false),
            Cmd::Wallpaper => self.wallpaper(),

            Cmd::SelectAll => self.here_mut().pick_all(),
            Cmd::SelectNone => self.here_mut().pick_none(),
            Cmd::SelectInvert => self.here_mut().pick_invert(),
            Cmd::SelectSame => {
                let p = self.here_mut();
                let exts: Vec<(bool, Vec<u8>)> = p.chosen().iter().map(|&c| (p.entry(c).is_dir(), p.list.ext(p.row(c)).to_ascii_lowercase())).collect();
                for pos in 0..p.len() {
                    let (i, dir) = (p.row(pos), p.entry(pos).is_dir());
                    if exts.iter().any(|(d, e)| *d == dir && p.list.ext(i).eq_ignore_ascii_case(e)) {
                        p.picked.set(i, true);
                    }
                }
            }

            Cmd::Pin | Cmd::Unpin => {
                let mut dirs = self.folders_or_here();
                dirs.retain(|p| self.is_pinned(p) == (c == Cmd::Unpin));
                if dirs.is_empty() {
                    return self.toast(c.icon(), if c == Cmd::Pin { "This is in the sidebar already" } else { "This isn\u{2019}t pinned to the sidebar" });
                }
                for p in dirs {
                    self.set_pinned(&p, c == Cmd::Pin);
                }
            }
            Cmd::TagMenu => {
                let items = self.tag_items();
                self.menu_by_cursor(items);
            }
            Cmd::TagNames => self.name_tags(),
            Cmd::FolderColor => self.color_menu(),
            Cmd::Duplicates | Cmd::Space => {
                if let Some(p) = self.one_folder() {
                    self.go(if c == Cmd::Space { Place::Space(p) } else { Place::Twins(p) });
                }
            }
            Cmd::SaveWorkspace => self.ask_workspace(),
            Cmd::SaveSearch => self.ask_search(),
            Cmd::EmptyBin => self.empty_bin(),
            Cmd::Restore => self.restore(),

            Cmd::AsDetails => self.set_view(|v| v.mode = Mode::Details),
            Cmd::AsTiles => self.set_view(|v| v.mode = Mode::Tiles),
            Cmd::AsGrid => self.set_view(|v| v.mode = Mode::Grid),
            Cmd::AsColumns => self.show_columns(),
            Cmd::Bigger | Cmd::Smaller => self.resize_icons(c == Cmd::Bigger),
            Cmd::NewMenu | Cmd::SortMenu | Cmd::ViewMenu | Cmd::ColumnMenu | Cmd::MoreMenu => {
                if c == Cmd::NewMenu {
                    self.find_new_kinds();
                }
                let items = match c {
                    Cmd::NewMenu => self.new_items(),
                    Cmd::SortMenu => self.sort_items(),
                    Cmd::ViewMenu => self.view_items(),
                    Cmd::ColumnMenu => self.column_items(),
                    _ => self.file_items(),
                };
                match self.ui.rect_of(Wid::Do(c)) {
                    Some(r) => self.open_menu(items, r, Wid::Do(c)),
                    None => self.menu_by_cursor(items),
                }
            }
            Cmd::ToggleHidden => {
                self.cfg.show_hidden = !self.cfg.show_hidden;
                self.changed();
                self.rearrange();
            }
            Cmd::ToggleExt => {
                self.cfg.show_ext = !self.cfg.show_ext;
                self.changed();
            }

            Cmd::ToggleSidebar => {
                self.cfg.sidebar = !self.cfg.sidebar;
                self.changed();
            }
            Cmd::ContextMenu => {
                self.find_tools();
                self.find_new_kinds();
                let items = if self.here().picked.count > 0 { self.file_items() } else { self.blank_items() };
                self.menu_by_cursor(items);
            }
            Cmd::WindowsMenu => self.windows_menu(),
            Cmd::FullScreen => self.acts.push(Act::FullScreen),
            Cmd::NextTheme => self.next_theme(),
            Cmd::Settings => self.open_settings(0),
            Cmd::Themes => self.open_settings(1),
            Cmd::Accounts => self.open_settings(5),
            Cmd::Keyboard => self.open_settings(6),
            Cmd::DefaultApps => self.open_settings(super::openers::PAGE),
            Cmd::Integrate => self.open_settings(7),
            Cmd::CopyWindow => self.picture_of_window(),
            Cmd::Quit => self.acts.push(Act::Quit),
            Cmd::Search => self.open_palette(),
            Cmd::CopyTo | Cmd::MoveTo => self.send_to(c == Cmd::MoveTo),
            Cmd::QuickLook => self.toggle_look(),
            Cmd::TogglePreview => {
                self.cfg.preview = !self.cfg.preview;
                self.changed();
            }
            Cmd::BulkRename => self.bulk_rename(),
            Cmd::Compare => self.compare_selection(),
            Cmd::Note => self.note_here(),
            Cmd::QuickShare => self.quick_share(false),
            Cmd::Scripts => self.menu_by_cursor(self.script_items()),
            Cmd::Shelve => self.shelve(),
            Cmd::ShowShelf => self.toggle_shelf(),
            Cmd::ShelfMove | Cmd::ShelfCopy => self.shelf_here(c == Cmd::ShelfMove),
            Cmd::ShelfZip => self.zip_shelf(),
            Cmd::ShelfClear => self.empty_shelf(),
            Cmd::Tidy => self.tidy(),
        }
    }

    /// Where opening an item leads, when it is a folder of some kind.
    pub fn enter(&self, pos: usize) -> Option<Place> {
        self.here().inside(pos)
    }

    fn open_chosen(&mut self) {
        let p = self.here();
        let chosen = if p.picked.count > 0 { p.chosen() } else { p.cursor.into_iter().filter(|&c| c < p.len()).collect() };
        if let [one] = chosen[..] {
            if let Some(to) = self.enter(one) {
                self.go(to);
                return;
            }
        }
        let (folders, files): (Vec<usize>, Vec<usize>) = chosen.into_iter().partition(|&c| self.enter(c).is_some());
        let places: Vec<Place> = folders.into_iter().filter_map(|c| self.enter(c)).collect();
        for p in places {
            self.add_tab(vec![p], false);
        }
        self.open_files(files);
    }

    /// Selected files, or the folder itself when nothing is selected.
    pub fn paths_or_here(&self) -> Vec<PathBuf> {
        let p = self.here();
        if (p.on_disk() || matches!(p.place, Place::Net(_))) && p.picked.count > 0 {
            p.chosen_paths()
        } else {
            p.place.folder().map(Path::to_path_buf).into_iter().collect()
        }
    }
    /// Selected folders, or the folder itself.
    pub fn folders_or_here(&self) -> Vec<PathBuf> {
        let p = self.here();
        let picked: Vec<PathBuf> = if p.on_disk() || matches!(p.place, Place::Net(_)) { p.chosen().into_iter().filter(|&c| p.entry(c).is_dir()).map(|c| p.path(c)).collect() } else { Vec::new() };
        if picked.is_empty() {
            p.place.folder().map(Path::to_path_buf).into_iter().collect()
        } else {
            picked
        }
    }

    /// The folder to do something with. A page without one, such as Home, stands for everything of
    /// the user's.
    pub fn one_folder(&self) -> Option<PathBuf> {
        self.folders_or_here().into_iter().next().or_else(|| match &self.here().place {
            Place::Archive { file, .. } => file.parent().map(Path::to_path_buf),
            Place::Search { within: Some(p), .. } => Some(p.clone()),
            Place::Compare { left, .. } => left.parent().map(Path::to_path_buf),
            _ => Known::Home.path(),
        })
    }

    pub fn set_pinned(&mut self, p: &Path, on: bool) {
        self.cfg.pins.retain(|q| path_key(&q.path) != path_key(p));
        if on {
            self.cfg.pins.push(Pin { path: p.into(), name: String::new() });
        }
        self.changed();
    }
    pub fn is_pinned(&self, p: &Path) -> bool {
        let k = path_key(p);
        self.cfg.pins.iter().any(|q| path_key(&q.path) == k)
    }

    /// Opens a menu next to the item the keyboard is on.
    pub fn menu_by_cursor(&mut self, items: Vec<Item>) {
        let p = self.here();
        let at = p.cursor.filter(|&c| c < p.flow.n).map(|c| p.flow.rect(c).offset(p.area.x, p.area.y - p.scroll.at));
        let area = p.area;
        let r = at.filter(|r| area.touches(r)).map(|r| Rect::new(r.x + 34.0, r.bottom() - 4.0, 0.0, 0.0)).unwrap_or(Rect::new(area.x + 24.0, area.y + 12.0, 0.0, 0.0));
        self.open_menu(items, r, Wid::None);
        // Whoever got here with the keyboard goes on with it.
        self.pick_first_item();
    }

    // Views

    /// Changes how the current folder is shown, and remembers it for that folder.
    pub fn set_view(&mut self, f: impl FnOnce(&mut View)) {
        let App { tabs, tab, cfg, .. } = self;
        let p = tabs[*tab].pane_mut();
        let old = p.view.clone();
        f(&mut p.view);
        if p.view == old {
            return;
        }
        let left = old.mode == Mode::Columns && p.view.mode != Mode::Columns;
        if left {
            (p.columns, cfg.in_columns) = (false, false);
        }
        p.keep_view(cfg, left);
        // The settings file shouldn't grow forever.
        while cfg.views.len() > 600 {
            cfg.views.pop_first();
        }
        if (old.sort, old.down, old.group) != (p.view.sort, p.view.down, p.view.group) {
            p.arrange(cfg);
        }
        p.see = Some(p.view.mode != old.mode);
        self.save_at = Some(self.ui.now + 0.8);
    }

    /// Shows folders beside each other, here and in what is opened from now on.
    fn show_columns(&mut self) {
        let App { tabs, tab, cfg, .. } = self;
        let p = tabs[*tab].pane_mut();
        (p.columns, cfg.in_columns) = (true, true);
        p.use_view(cfg);
        p.arrange(cfg);
        p.see = Some(true);
        if p.view.mode != Mode::Columns {
            self.toast(glyph::BESIDE, "Folders open in columns from now on");
        }
        self.save_at = Some(self.ui.now + 0.8);
    }

    pub fn sort_by(&mut self, c: Column, down: Option<bool>) {
        self.set_view(|v| {
            // Newest and largest first is what people nearly always want.
            let first = matches!(c, Column::Modified | Column::Created | Column::Size);
            v.down = down.unwrap_or(if v.sort == c { !v.down } else { first });
            v.sort = c;
        });
    }

    fn resize_icons(&mut self, up: bool) {
        const SIZES: [f32; 7] = [48.0, 64.0, 80.0, 96.0, 128.0, 176.0, 256.0];
        self.set_view(|v| match (v.mode, up) {
            (Mode::Grid, true) => v.icon = SIZES.into_iter().find(|s| *s > v.icon).unwrap_or(256.0),
            (Mode::Grid, false) if v.icon > 48.0 => v.icon = SIZES.into_iter().rev().find(|s| *s < v.icon).unwrap_or(48.0),
            (Mode::Grid, false) => v.mode = Mode::Tiles,
            (Mode::Tiles, true) => (v.mode, v.icon) = (Mode::Grid, 64.0),
            (Mode::Tiles, false) => v.mode = Mode::Details,
            (Mode::Details, true) => v.mode = Mode::Tiles,
            (Mode::Details, false) | (Mode::Columns, _) => {}
        });
    }

    pub fn forget_view(&mut self) {
        let App { tabs, tab, cfg, .. } = self;
        let p = tabs[*tab].pane_mut();
        cfg.views.remove(&p.place.key());
        p.use_view(cfg);
        p.arrange(cfg);
        self.changed();
    }
    pub fn view_to_default(&mut self) {
        let (old, v) = (self.cfg.default_view.mode, self.here().view.clone());
        self.cfg.default_view = View { mode: if v.mode == Mode::Columns { old } else { v.mode }, ..v };
        self.forget_view();
    }

    /// Sorts and filters every open list again after a setting changed.
    pub fn rearrange(&mut self) {
        let App { tabs, cfg, .. } = self;
        tabs.iter_mut().flat_map(Tab::lists_mut).for_each(|p| p.arrange(cfg));
    }

    fn next_theme(&mut self) {
        let dark = self.ui.t.dark;
        let all: Vec<String> = presets().iter().chain(&self.cfg.custom_themes).filter(|p| p.dark == dark).map(|p| p.name.clone()).collect();
        let now = if dark { &mut self.cfg.dark_theme } else { &mut self.cfg.light_theme };
        let i = all.iter().position(|n| n == now).unwrap_or(0);
        *now = all[(i + 1) % all.len()].clone();
        self.restyle();
        self.changed();
    }
    pub fn set_theme_mode(&mut self, m: ThemeMode) {
        self.cfg.theme_mode = m;
        self.restyle();
        self.changed();
    }
    pub fn set_density(&mut self, d: Density) {
        self.cfg.density = d;
        self.changed();
    }

    // Tabs and panes

    /// Splits the tab in two, or joins it again.
    pub fn toggle_split(&mut self, place: Option<Place>) {
        let id = self.id();
        let t = &mut self.tabs[self.tab];
        if t.panes.len() > 1 {
            match place {
                Some(p) => {
                    let id = t.panes[1 - t.active].id;
                    self.go_in(id, p);
                }
                None => {
                    let p = t.panes.remove(1 - t.active);
                    t.active = 0;
                    self.let_go(vec![p]);
                }
            }
            return;
        }
        let place = place.unwrap_or_else(|| t.pane().place.clone());
        let pane = super::pane::Pane::new(id, place, &self.cfg);
        t.panes.push(pane);
        t.active = 1;
        t.share = 0.5;
        self.reload(id);
    }

    pub fn duplicate_tab(&mut self, i: usize) {
        let places = self.tabs[i].panes.iter().map(|p| p.place.clone()).collect();
        self.tab = i;
        self.add_tab(places, true);
    }
    pub fn close_others(&mut self, i: usize) {
        for j in (0..self.tabs.len()).rev().filter(|&j| j != i) {
            let t = self.tabs.remove(j);
            self.put_away(t);
        }
        self.show_tab(0);
    }
    pub fn tab_to_window(&mut self, i: usize) {
        let t = self.tabs[i].panes.iter().map(|p| p.place.to_text()).collect();
        self.acts.push(Act::NewWindow(t));
        self.close_tab(i);
        self.closed.pop();
    }

    pub fn open_workspace(&mut self, i: usize) {
        let Some(w) = self.cfg.workspaces.get(i).cloned() else { return };
        let old = self.tabs.len();
        self.tab = old - 1;
        for t in &w.tabs {
            let places: Vec<Place> = t.iter().filter_map(|s| Place::parse(s)).collect();
            if !places.is_empty() {
                self.add_tab(places, true);
            }
        }
        // It takes the place of what was open, which can still be brought back.
        if self.tabs.len() > old {
            for t in self.tabs.drain(..old).collect::<Vec<_>>() {
                self.put_away(t);
            }
            self.show_tab(0);
        }
    }

    // The address bar

    fn edit_path(&mut self) {
        let text = match &self.here().place {
            Place::Folder(p) => p.to_string_lossy().into_owned(),
            Place::Archive { file, inner } => super::place::archive_parts(inner).1.map(String::from).unwrap_or_else(|| Place::path_in(file, inner).to_string_lossy().into_owned()),
            Place::Search { text, .. } => text.clone(),
            _ => String::new(),
        };
        self.path.field = Field::new(text);
        self.path.field.select_all();
        self.path.field.touched = self.ui.now;
        self.path.hints.clear();
        self.path.at = None;
        self.focus = Focus::Path;
    }

    /// Looks for folders that continue what has been typed.
    pub fn path_changed(&mut self) {
        let text = self.path.field.text.clone();
        self.path.at = None;
        self.path.hints.retain(|h| goes_on(&h.to_string_lossy(), &text));
        let pane = self.here().id;
        let here = self.here().place.folder().map(Path::to_path_buf);
        // Someone who knows where they are going also gets the places they go to most.
        let low = text.to_lowercase();
        let mut often: Vec<(&String, u32)> = self.cfg.visits.iter().filter(|(k, _)| !low.is_empty() && k.rsplit('\\').next().is_some_and(|n| n.starts_with(&low))).map(|(k, v)| (k, *v)).collect();
        often.sort_by_key(|v| std::cmp::Reverse(v.1));
        let often: Vec<PathBuf> = often.into_iter().take(3).map(|(k, _)| PathBuf::from(k)).collect();
        let hidden = self.cfg.show_hidden;
        let typed = text.clone();
        self.work.run(
            move || {
                let mut out: Vec<PathBuf> = Vec::new();
                if let Some(Place::Folder(p)) = Place::typed(&text, here.as_deref()) {
                    let whole = text.ends_with(['\\', '/']) || text.ends_with(':');
                    let (dir, start) = if whole { (p, String::new()) } else { (p.parent().map(Path::to_path_buf).unwrap_or_default(), p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()) };
                    if let Ok(l) = crate::sys::list::read(&dir, &mut |_| true) {
                        let mut hits: Vec<(Vec<u8>, PathBuf)> = (0..l.len()).filter(|&i| l.entries[i].is_dir() && (hidden || !l.entries[i].is_hidden()) && l.name(i).to_lowercase().starts_with(&start)).map(|i| (l.name_bytes(i).to_vec(), l.path(i))).collect();
                        hits.sort_by(|a, b| crate::sys::sort::natural(&a.0, &b.0));
                        out.extend(hits.into_iter().map(|h| h.1).take(8));
                    }
                }
                for p in often {
                    if p.is_dir() && !out.contains(&p) {
                        out.push(p);
                    }
                }
                out.truncate(9);
                out
            },
            move |app, hints| {
                if app.focus == Focus::Path && app.here().id == pane && app.path.field.text == typed {
                    app.path.hints = hints;
                }
            },
        );
    }

    pub fn path_enter(&mut self, k: Key) {
        let text = self.path.field.text.trim().to_string();
        self.focus = Focus::Files;
        if text.is_empty() {
            return;
        }
        let here = self.here().place.folder().map(Path::to_path_buf);
        let Some(place) = Place::typed(&text, here.as_deref()) else {
            if self.here().place.archive_results() {
                return self.search_archive(&text);
            }
            // Something else to search for, unless it is an address on the web.
            let within = if let Place::Search { within, .. } = &self.here().place { Some(within.clone()) } else { None };
            if let Some(within) = within.filter(|_| !text.contains("://")) {
                let place = Place::Search { text, within };
                return if k.alt { self.add_tab(vec![place], true) } else { self.go(place) };
            }
            return self.run_program(&text, here);
        };
        let Place::Folder(p) = &place else {
            let file = super::place::github_file(&text);
            if k.alt { self.add_tab(vec![place], true) } else { self.go(place) }
            if let Some(name) = file {
                self.select_soon(self.here().id, name.into());
            }
            return;
        };
        // A file gets selected in its folder. Something that isn't there may be a program to run.
        let (p, tab) = (p.clone(), k.alt);
        let q = p.clone();
        let pane = self.here().id;
        let origin = self.here().place.clone();
        let enter = text.ends_with(['\\', '/']) || matches!(&origin, Place::Archive { file, .. } if *file == p);
        self.work.run(
            move || match std::fs::metadata(&q) {
                Ok(m) if m.is_dir() => (true, Some(Place::Folder(q))),
                found => (found.is_ok(), Place::into_archive(&q, enter)),
            },
            move |app, (there, place)| match place {
                _ if app.here().id != pane || app.here().place != origin || app.path.field.text.trim() != text || app.focus != Focus::Files => {}
                Some(place) if tab => app.add_tab(vec![place], true),
                Some(place) => app.go(place),
                None if there => app.reveal(&p),
                None if text.contains(['\\', '/', ':']) => app.go(Place::Folder(p)),
                None => app.run_program(&text, here),
            },
        );
    }

    /// Opens the folder a file is in and selects it.
    pub fn reveal(&mut self, p: &Path) {
        let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { return };
        let id = self.here().id;
        self.go_in(id, Place::Folder(dir.into()));
        self.select_soon(id, name.to_os_string());
    }

    /// Selects something in a list, now or as soon as it is there.
    fn select_soon(&mut self, id: u32, name: std::ffi::OsString) {
        if let Some((p, cfg)) = self.pane_and_cfg(id) {
            p.want = vec![name];
            if !p.list.is_empty() && p.find_wanted(cfg) {
                p.reveal();
            }
        }
    }

    // Renaming

    pub fn start_rename(&mut self) {
        let p = self.here();
        if p.picked.count > 1 {
            return self.run(Cmd::BulkRename);
        }
        let Some(pos) = p.cursor.filter(|&c| c < p.len() && (p.is_picked(c) || p.picked.count == 0)) else { return };
        if !(p.on_disk() || p.caps.rename) {
            return;
        }
        let (row, id) = (p.row(pos), p.id);
        let name = p.list.name(row).into_owned();
        // Leave the extension alone unless someone means to change it.
        let ext = p.list.ext(row).len();
        let stem = if ext > 0 { name.len() - ext - 1 } else { name.len() };
        let mut field = Field::new(name);
        field.select(0, stem);
        field.touched = self.ui.now;
        self.rename = Some(Rename { pane: id, row, field, problem: None });
        self.focus = Focus::Rename;
        self.here_mut().reveal();
    }

    /// Saves the new name and starts on the next file, for renaming several in a row.
    pub fn rename_next(&mut self, back: bool) {
        self.finish_rename(true);
        let p = self.here_mut();
        let Some(c) = p.cursor else { return };
        let to = if back { c.checked_sub(1) } else { (c + 1 < p.len()).then_some(c + 1) };
        if let Some(to) = to {
            p.pick_only(to);
            self.start_rename();
        }
    }

    // Tags and colours

    pub fn toggle_tag(&mut self, t: u8) {
        if t as usize >= TAGS.len() {
            return self.clear_tags();
        }
        let paths = self.paths_or_here();
        let keys: Vec<String> = paths.iter().map(|p| path_key(p)).collect();
        // Mixed selections all get the tag first. Only a second press takes it away.
        let all = keys.iter().all(|k| self.cfg.tags.get(k).is_some_and(|v| v.contains(&t)));
        for k in keys {
            let v = self.cfg.tags.entry(k.clone()).or_default();
            v.retain(|x| *x != t);
            if !all {
                v.push(t);
                v.sort();
            }
            if v.is_empty() {
                self.cfg.tags.remove(&k);
            }
        }
        self.remark();
    }
    /// Gives the tags names of their own, such as "Urgent" for the red one.
    pub fn name_tags(&mut self) {
        const FIELDS: [&str; TAGS.len()] = ["tag 0", "tag 1", "tag 2", "tag 3", "tag 4", "tag 5", "tag 6", "tag 7"];
        let mut d = Dialog::new("Names of the tags", glyph::TAG, |app| {
            for (name, (plain, color)) in FIELDS.into_iter().zip(TAGS) {
                let mut r = app.form.take(34.0);
                app.ui.c.round(r.cut_left(30.0).center(13.0, 13.0), 6.5, color);
                app.field_in(r, name, plain);
                app.ui.describe(Wid::Field(name), |n| n.name = plain.into());
                app.f_gap(6.0);
            }
        });
        for (name, old) in FIELDS.into_iter().zip(&self.cfg.tag_names) {
            d = d.field(name, old);
        }
        self.open_dialog(d.ok("Save", |app| {
            let new = FIELDS.map(|f| app.said(f).trim().to_string());
            app.cfg.tag_names = if new.iter().all(String::is_empty) { Vec::new() } else { new.to_vec() };
            app.changed();
        }));
    }

    pub fn clear_tags(&mut self) {
        for p in self.paths_or_here() {
            self.cfg.tags.remove(&path_key(&p));
        }
        self.remark();
    }
    pub fn color_folders(&mut self, c: u8) {
        for p in self.folders_or_here() {
            if c as usize >= TAGS.len() {
                self.cfg.folder_colors.remove(&path_key(&p));
            } else {
                self.cfg.folder_colors.insert(path_key(&p), c);
            }
        }
        self.remark();
    }
    pub fn remark(&mut self) {
        let App { tabs, cfg, .. } = self;
        for p in tabs.iter_mut().flat_map(Tab::lists_mut) {
            p.mark(cfg);
            if p.view.sort == Column::Tags {
                p.arrange(cfg);
            }
        }
        self.changed();
    }

    // Menus of the sidebar

    pub fn side_items(&self, i: usize) -> Vec<Item> {
        let Some(row) = self.side.rows.get(i) else { return Vec::new() };
        let mut out = Vec::new();
        if let What::Go(p) = &row.what {
            let (a, b, c) = (p.clone(), p.clone(), p.clone());
            out.push(Item::new("Open", glyph::OPEN, move |app| app.go(a.clone())));
            out.push(Item::new("Open in new tab", glyph::NEW_WINDOW, move |app| app.add_tab(vec![b.clone()], true)));
            out.push(Item::new("Open on the other side", glyph::SPLIT, move |app| app.toggle_split(Some(c.clone()))));
            if let Some(f) = p.folder().map(Path::to_path_buf) {
                let g = f.clone();
                out.push(Item::new("Copy path", glyph::LINK, move |app| app.copy_said(&g.to_string_lossy(), "the path")).line());
                if !self.is_pinned(&f) {
                    out.push(Item::new("Pin to sidebar", glyph::PIN, move |app| {
                        app.cfg.pins.push(Pin { path: f.clone(), name: String::new() });
                        app.changed();
                    }));
                }
            }
            if row.section == "drives" {
                out.extend(self.drive_items(p));
            }
        }
        if let What::Workspace(w) = row.what {
            out.push(Item::new("Open", glyph::OPEN, move |app| app.open_workspace(w)));
        }
        if let Some(rename) = self.row_rename(i) {
            out.push(Item::new("Rename\u{2026}", glyph::RENAME, rename).keys("F2").line());
        }
        match (&row.what, row.section, row.own) {
            (What::Go(Place::Cloud { account, .. }), ..) => out.extend(self.account_items(account)),
            (_, "pinned", Some(n)) => {
                if let Some(path) = self.cfg.pins.get(n).map(|p| p.path.clone()) {
                    out.push(Item::new("Unpin from sidebar", glyph::UNPIN, move |app| {
                        app.cfg.pins.retain(|p| p.path != path);
                        app.changed();
                    }));
                }
            }
            (_, "smart" | "workspaces", Some(n)) => {
                let search = (row.section == "smart").then(|| self.cfg.searches.get(n).cloned()).flatten();
                let space = (row.section == "workspaces").then(|| self.cfg.workspaces.get(n).cloned()).flatten();
                out.push(Item { danger: true, ..Item::new("Remove", glyph::DELETE, move |app| {
                    if let Some(i) = app.cfg.searches.iter().position(|s| Some(s) == search.as_ref()) {
                        app.cfg.searches.remove(i);
                    }
                    if let Some(i) = app.cfg.workspaces.iter().position(|w| Some(w) == space.as_ref()) {
                        app.cfg.workspaces.remove(i);
                    }
                    app.changed();
                }) });
            }
            (What::Go(Place::Tag(_)), ..) => out.push(self.item(Cmd::TagNames)),
            _ => {}
        }
        if row.what_is_bin() {
            out.push(Item { danger: true, ..self.item(Cmd::EmptyBin) }.line());
        }
        out
    }

    /// Which sections the sidebar shows.
    pub fn section_items(&self) -> Vec<Item> {
        let mut out = vec![Item::heading("Show in sidebar")];
        for (id, title) in super::side::SECTIONS {
            let on = self.cfg.sections.iter().any(|s| s == id);
            out.push(
                Item::plain(title, move |app| {
                    if on {
                        app.cfg.sections.retain(|s| s != id);
                    } else {
                        app.cfg.sections.push(id.into());
                    }
                    app.changed();
                })
                .on(on),
            );
        }
        out
    }

    pub fn page_button(&mut self, side: u8, n: u8) {
        self.activate(side);
        match n {
            0 => {
                let id = self.here().id;
                self.here_mut().state = State::Loading;
                self.read_again(id);
            }
            1 => self.reconnect(),
            3 => self.search_deeper(),
            4 => self.network_sign_in(),
            5 => self.type_server(),
            200 => {
                let t = &mut self.tabs[self.tab];
                if t.panes.len() > 1 {
                    let p = t.panes.remove(side as usize);
                    t.active = 0;
                    self.let_go(vec![p]);
                }
            }
            _ => {}
        }
    }

    /// Enter in the filter box opens the highlighted item. With nothing left to open, or with
    /// Ctrl, it looks for the same words in subfolders. A whole path leads to where it says.
    pub fn filter_enter(&mut self, k: Key) {
        let text = &self.here().filter.text;
        if self.here().order.is_empty() && is_whole_path(text.trim()) {
            self.path.field = Field::new(text.clone());
            self.path_enter(k);
        } else if k.ctrl || self.here().order.is_empty() {
            self.search_deeper();
        } else {
            self.focus = Focus::Files;
            self.run(Cmd::Open);
        }
    }

    fn search_archive(&mut self, text: &str) {
        if let Place::Archive { file, inner } = &self.here().place {
            let dir = super::place::archive_parts(inner).0;
            self.go(Place::Archive { file: file.clone(), inner: format!("{dir}{}{text}", super::remote::FIND) });
        }
    }

    fn search_deeper(&mut self) {
        let p = self.here();
        let text = p.filter.text.trim().to_string();
        if !text.is_empty() {
            if matches!(p.place, Place::Archive { .. }) {
                return self.search_archive(&text);
            }
            if p.caps.search && matches!(p.place, Place::Cloud { .. }) {
                return self.search_account(text);
            }
            let within = p.place.folder().map(Path::to_path_buf);
            self.go(Place::Search { text, within });
        }
    }
}

/// Whether this says where something is from the drive on, which no name and no search does.
fn is_whole_path(t: &str) -> bool {
    let t = t.trim_start_matches('"');
    let b = t.as_bytes();
    b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/') || t.starts_with("\\\\") || t.starts_with("~\\") || t.starts_with('%') && t.contains("%\\")
}

/// Whether a folder can be what someone is still typing.
fn goes_on(folder: &str, typed: &str) -> bool {
    let (f, t) = (folder.trim_end_matches('\\').to_lowercase(), typed.trim().to_lowercase().replace('/', "\\"));
    let (above, name) = f.rsplit_once('\\').unwrap_or(("", &f));
    let (dir, start) = t.rsplit_once('\\').unwrap_or(("", &t));
    !t.is_empty() && name.starts_with(start) && (dir.is_empty() || above.strip_suffix(dir).is_some_and(|s| s.is_empty() || s.ends_with('\\')))
}

impl super::side::Row {
    fn what_is_bin(&self) -> bool {
        matches!(self.what, What::Go(Place::Bin))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_one_saved_search() {
        let mut s = super::super::stage::Stage::new("remove-one-search", &[]);
        s.0.cfg.sections = vec!["smart".into()];
        s.0.cfg.searches = ["a", "b"].map(|t| crate::config::SavedSearch { name: "Files".into(), text: t.into(), within: None }).into();
        s.0.changed();
        s.frame();
        let i = s.0.side.rows.iter().position(|r| r.own == Some(1)).unwrap();
        let remove = s.0.side_items(i).into_iter().find(|i| i.label == "Remove").unwrap().run.unwrap();
        s.0.cfg.searches.swap(0, 1);
        remove(&mut s.0);
        assert_eq!(s.0.cfg.searches.iter().map(|s| &*s.text).collect::<Vec<_>>(), ["a"]);
    }
    #[test]
    fn rename_after_sidebar_shift() {
        let mut s = super::super::stage::Stage::new("rename-shift", &["one/file", "two/file"]);
        s.0.cfg.sections = vec!["pinned".into()];
        s.0.cfg.pins = ["one", "two"].map(|n| Pin { name: n.into(), path: s.1.join(n) }).into();
        s.0.changed();
        s.frame();
        let i = s.0.side.rows.iter().position(|r| r.own == Some(1)).unwrap();
        let rename = s.0.side_items(i).into_iter().find(|i| i.label.starts_with("Rename")).unwrap().run.unwrap();
        s.0.cfg.pins.swap(0, 1);
        s.0.changed();
        s.frame();
        rename(&mut s.0);
        assert_eq!(s.0.form.text("text"), "two");
    }
    #[test]
    fn folders_that_go_on() {
        for typed in ["c:\\us", "C:/Users", "users", "US", "\\us"] {
            assert!(goes_on("C:\\Users", typed), "{typed}");
        }
        for typed in ["", "c:\\users\\", "d:\\us", "sers", "c:\\users\\me", "x\\us"] {
            assert!(!goes_on("C:\\Users", typed), "{typed}");
        }
        assert!(goes_on("C:\\work\\site\\src", "site\\s"));
        assert!(!goes_on("C:\\work\\mysite\\src", "site\\s"));
        assert!(goes_on("\\\\nas\\Films", "\\\\nas\\f"));
    }

    #[test]
    fn tab_ignores_old_hint() {
        let mut s = super::super::stage::Stage::new("hint-change", &[]);
        let a = &mut s.0;
        a.edit_path();
        a.path.hints.push(s.1.join("old"));
        let new = s.1.join("new").to_string_lossy().into_owned();
        a.path.field.set(&new);
        a.path_changed();
        a.key(Key::new(0x09));
        assert_eq!(a.path.field.text, new);
    }

    #[test]
    fn commands_say_why_not() {
        let mut s = super::super::stage::Stage::new("why-not", &["one.txt"]);
        let said = |s: &mut super::super::stage::Stage, c: Cmd| {
            s.0.toasts.clear();
            s.0.run(c);
            s.0.toasts.last().map(|t| t.text().to_string()).unwrap_or_default()
        };
        assert_eq!(said(&mut s, Cmd::Copy), "Select a file or folder first");
        assert_eq!(said(&mut s, Cmd::Extract), "Select an archive first");
        s.0.run(Cmd::TagMenu);
        assert!(s.0.menu.take().is_some(), "the open folder can have tags");
        s.0.here_mut().pick_only(0);
        assert_eq!(said(&mut s, Cmd::Restore), "Only things in the Recycle Bin can be restored");
        assert_eq!(said(&mut s, Cmd::Copy), "");
        s.0.go(Place::Home);
        s.settle();
        for c in [Cmd::CopyPath, Cmd::Properties, Cmd::Pin, Cmd::TagMenu] {
            assert_eq!(said(&mut s, c), "Select a file or folder first");
        }
        // What is about a folder takes everything of the user's there.
        assert_eq!(s.0.one_folder(), Known::Home.path());
    }

    #[test]
    fn a_path_can_be_typed_into_the_search_box() {
        let mut s = super::super::stage::Stage::new("path-in-search", &["Sub/four.txt", "one.txt"]);
        let place = |s: &super::super::stage::Stage| s.0.here().place.clone();
        let search = |s: &mut super::super::stage::Stage, text: &str| {
            s.0.focus = Focus::Filter;
            text.chars().for_each(|c| s.0.typed(c));
            s.keys("Enter");
        };
        let (top, sub) = (s.1.clone(), s.1.join("Sub"));
        search(&mut s, &sub.display().to_string());
        s.settle();
        assert_eq!((place(&s), &*s.0.here().filter.text), (Place::Folder(sub.clone()), ""));
        // As Windows copies it, and leading to a file.
        search(&mut s, &format!("\"{}\"", top.join("one.txt").display()));
        s.settle();
        assert_eq!((place(&s), s.0.here().chosen().len()), (Place::Folder(top.clone()), 1));
        // Everything else is still looked for further down.
        search(&mut s, "sub\\four");
        assert_eq!(place(&s), Place::Search { text: "sub\\four".into(), within: Some(top) });
        for t in ["C:/x", "\\\\nas\\photos", "~\\Desktop", "%TEMP%\\x"] {
            assert!(is_whole_path(t), "{t}");
        }
        for t in ["C:", "c:x", "~$plan.docx", "100%", "sub\\four", "\\four", "size:>1", ""] {
            assert!(!is_whole_path(t), "{t}");
        }
    }

    #[test]
    fn addresses_lead_into_archives() {
        let mut s = super::super::stage::Stage::new("into-archive", &["Sub/four.txt", "one.txt"]);
        let zip = s.1.join("x.zip");
        archive::create(&zip, &[s.1.join("Sub"), s.1.join("one.txt")], archive::Format::Zip, archive::Level::Normal, None, &archive::Control { cancel: &Default::default(), progress: &|_, _, _| {} }).unwrap();
        let shown = |a: &App| (a.here().place.clone(), a.here().chosen().iter().map(|&c| a.here().name_at(c).into_string().unwrap()).collect::<Vec<_>>());
        let go = |s: &mut super::super::stage::Stage, text: String| {
            s.0.edit_path();
            s.0.path.field.set(&text);
            s.0.path_enter(Key::new(0x0d));
            s.settle();
        };
        let inside = |inner: &str| Place::Archive { file: zip.clone(), inner: inner.into() };
        go(&mut s, format!("{}\\sub", zip.display()));
        assert_eq!(shown(&s.0), (inside("Sub"), vec![]));
        // The address says where that is, and leads back there.
        s.0.edit_path();
        let text = s.0.path.field.text.clone();
        assert_eq!(text, format!("{}\\Sub", zip.display()));
        s.0.path_enter(Key::new(0x0d));
        s.settle();
        assert_eq!(shown(&s.0).0, inside("Sub"));
        go(&mut s, format!("{}\\Sub\\four.txt", zip.display()));
        assert_eq!(shown(&s.0), (inside("Sub"), vec!["four.txt".to_string()]));
        s.0.run(Cmd::CopyPath);
        assert_eq!(s.0.clip_text().unwrap(), format!("{}\\Sub\\four.txt", zip.display()));
        go(&mut s, format!("{}\\nothing", zip.display()));
        assert!(matches!(&s.0.here().state, State::Failed { title, .. } if title.contains("isn\u{2019}t there")));
        // Without anything behind it, an archive is a file like any other.
        s.0.go(Place::Home);
        s.settle();
        go(&mut s, zip.display().to_string());
        assert_eq!(shown(&s.0), (Place::Folder(s.1.clone()), vec!["x.zip".to_string()]));
        go(&mut s, format!("{}\\", zip.display()));
        assert_eq!(shown(&s.0).0, inside(""));
    }

    #[test]
    fn late_address_after_tab_switch() {
        let mut s = super::super::stage::Stage::new("late-address", &["sub/a"]);
        s.0.path.field.set(&s.1.join("sub").to_string_lossy());
        s.0.path_enter(Key::new(0x0d));
        s.0.add_tab(vec![Place::Folder(s.1.clone())], true);
        s.settle();
        assert_eq!(s.0.here().place.folder(), Some(s.1.as_path()));
    }
}
