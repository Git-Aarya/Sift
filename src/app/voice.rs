//! Labels that cannot be recovered from a hit are kept only while a reader is listening.
use access::{Do, Node, Role, Snapshot};
use gfx::{hash_of, FxMap, FxSet, Rect};

use super::{App, Focus, Place, side::What};
use crate::cmd::Cmd;
use crate::config::Column;
use crate::sys::{fmt, kind};
use crate::ui::{Hit, Ui, Wid};

#[derive(Default)]
pub struct Speech {
    labels: FxMap<Wid, Node>,
    text: Vec<(usize, Node)>,
    focus: Option<Wid>,
    pub(super) say: Vec<String>,
    last: Option<f64>,
    search: Option<(u64, usize)>,
    due: Option<f64>,
}

impl Speech {
    pub fn clear(&mut self) {
        self.labels.clear();
        self.text.clear();
        self.focus = None;
    }
    #[cfg(test)]
    pub fn name(&self, id: Wid) -> Option<&str> {
        self.labels.get(&id).map(|n| n.name.as_str())
    }
}

fn button() -> Node {
    Node { enabled: true, invoke: true, focus: true, role: Role::Button, ..Node::default() }
}

fn pixels(r: Rect, k: f32) -> [i32; 4] {
    [r.x, r.y, r.right(), r.bottom()].map(|v| (v * k).round() as i32)
}

impl Ui {
    pub fn describe(&mut self, id: Wid, write: impl FnOnce(&mut Node)) {
        if let Some(s) = &mut self.speech { write(s.labels.entry(id).or_insert_with(button)); }
    }

    pub fn spoken_focus(&mut self, id: Wid) {
        if let Some(s) = &mut self.speech { s.focus = Some(id); }
    }

    pub fn disabled_button(&mut self, id: Wid, r: Rect, label: &str) {
        let Some(s) = &mut self.speech else { return };
        let r = r.and(&self.c.seen());
        if r.is_empty() || label.is_empty() { return }
        s.text.push((self.hits.len(), Node {
            id: hash_of(&("disabled", id, label)), role: Role::Button, name: label.into(),
            rect: pixels(r, self.c.scale), ..Default::default()
        }));
    }

    pub fn spoken_text(&mut self, r: Rect, id: u32, text: &str, progress: Option<f32>) {
        let Some(s) = &mut self.speech else { return };
        let r = r.and(&self.c.seen());
        if r.is_empty() || text.is_empty() { return }
        let role = if progress.is_some() { Role::Progress } else { Role::Text };
        let value = progress.filter(|v| *v >= 0.0).map(|v| format!("{:.0}", v * 100.0)).unwrap_or_default();
        let key = if id == 0 { hash_of(&("note", text, s.text.len())) } else { hash_of(&("card", id)) };
        s.text.push((self.hits.len(), Node { id: key, name: text.into(), value, role, enabled: true, rect: pixels(r, self.c.scale), ..Default::default() }));
    }
}

impl App {
    pub fn speak_frame(&mut self) -> Option<(Snapshot, Vec<String>)> {
        let now = self.ui.now;
        let s = self.ui.speech.as_ref()?;
        if self.ui.moving && s.last.is_some_and(|at| now - at < 0.1) { return None }
        let search = if let Some(p) = &self.palette {
            p.spoken_count().map(|count| (hash_of(&p.field.text), count))
        } else {
            let p = self.here();
            if !p.filter.text.is_empty() { Some((hash_of(&p.filter.text), p.len())) }
            else if matches!(p.place, Place::Search { .. }) && matches!(p.state, super::pane::State::Ready) {
                Some((hash_of(&p.place.to_text()), p.len()))
            } else { None }
        };
        let s = self.ui.speech.as_mut()?;
        s.last = Some(now);
        if s.search != search {
            s.search = search;
            s.due = search.map(|_| now + 0.45);
        }
        if let (Some(at), Some((_, count))) = (s.due, search) {
            if now >= at {
                s.say.push(fmt::plural(count as u64, "result", "results"));
                s.due = None;
            }
        }
        let say = std::mem::take(&mut s.say);
        if let Some(at) = s.due { self.ui.wake_in(at - now); }
        Some((self.spoken(), say))
    }

    fn keyboard(&self) -> Wid {
        if self.menu.is_some() || self.palette.is_some() {
            return self.ui.speech.as_ref().and_then(|s| s.focus).unwrap_or(if self.menu.is_some() { Wid::None } else { Wid::PaletteField });
        }
        match self.focus {
            Focus::Files => self.here().cursor.map_or(self.ui.focus, |i| Wid::Row(self.tabs[self.tab].active as u8, i as u32)),
            Focus::Side => {
                let i = self.side.at;
                if self.side.rows.get(i).is_some_and(|r| matches!(r.what, What::Head { .. })) { Wid::SideFold(i as u16) } else { Wid::Side(i as u16) }
            }
            Focus::Rename => Wid::RenameField,
            Focus::Filter => Wid::SearchBox,
            Focus::Path => self.path.at.map_or(Wid::PathField, |i| Wid::PathHint(i as u8)),
            Focus::Palette => Wid::PaletteField,
            Focus::Form => self.ui.focus,
        }
    }

    fn spoken_hit(&self, hit: &Hit, context: u64) -> Option<Node> {
        let id = hit.id;
        let mut n = self.ui.speech.as_ref().and_then(|s| s.labels.get(&id)).cloned().unwrap_or_else(button);
        let tab = self.tabs.get(self.tab)?;
        let pane = |side: u8| tab.panes.get(side as usize);
        let names = self.names();
        let tip = hit.tip.as_deref().unwrap_or("");
        if n.help.is_empty() { n.help = tip.into(); }
        n.rect = pixels(hit.r, self.ui.c.scale);
        n.id = hash_of(&(context, id));
        match id {
            Wid::Row(side, pos) | Wid::Strip(side, _, pos) => {
                let p = if let Wid::Strip(_, column, _) = id { self.strip(side, column)? } else { pane(side)? };
                let pos = pos as usize;
                let i = *p.order.get(pos)? as usize;
                let e = p.list.entries.get(i)?;
                n.id = hash_of(&("row", p.id, p.path(pos)));
                n.name = p.list.name(i).to_string();
                n.role = Role::Item;
                let mut details = vec![kind::type_name(e.kind, p.list.ext(i)).to_string()];
                if let Some(bytes) = e.known_size() { details.push(fmt::size(bytes)); }
                if e.modified != 0 { details.push(fmt::date(e.modified)); }
                n.value = details.join(", ");
                n.help = n.value.clone();
                n.selected = Some(p.is_picked(pos));
                n.place = Some((pos as u32 + 1, p.len() as u32));
            }
            Wid::Group(side, i) => {
                n.role = Role::Header;
                n.name = pane(side)?.groups.get(i as usize)?.title.clone();
            }
            Wid::Head(side, i) => {
                let p = pane(side)?;
                let col = if i == 0 { Column::Name } else { super::files::columns(p, &self.cfg, p.area.w - 12.0).get(i as usize - 1)?.id };
                n.role = Role::Header;
                n.name = col.title().into();
                if p.view.sort == col { n.name.push_str(if p.view.down { ", descending" } else { ", ascending" }); }
            }
            Wid::Tab(i) | Wid::TabClose(i) => {
                let p = self.tabs.get(i as usize)?.pane();
                n.name = names.title(&p.place);
                n.id = hash_of(&("tab", p.id, matches!(id, Wid::TabClose(_))));
                if matches!(id, Wid::Tab(_)) {
                    n.role = Role::Tab;
                    n.selected = Some(i as usize == self.tab);
                } else { n.name = format!("Close {}", n.name); }
            }
            Wid::Side(i) | Wid::SideFold(i) => {
                let row = self.side.rows.get(i as usize)?;
                n.name = row.title.clone();
                n.role = Role::TreeItem;
                if let What::Head { folded } = row.what { n.expanded = Some(!folded); }
                else { n.selected = Some(row.place() == Some(&self.here().place)); }
            }
            Wid::Crumb(_, super::chrome::MORE_CRUMBS) => n.name = "Folders above".into(),
            Wid::Crumb(side, i) | Wid::CrumbNext(side, i) => {
                n.name = names.title(pane(side)?.place.trail().get(i as usize)?);
                if matches!(id, Wid::CrumbNext(..)) { n.name = format!("Folders in {}", n.name); }
            }
            Wid::Do(cmd) => { n.name = cmd.title().into(); n.help = self.keys.label(cmd); }
            Wid::PathHint(i) => n.name = self.path.hints.get(i as usize)?.display().to_string(),
            Wid::PathBlank(_) => n.name = "Edit address".into(),
            Wid::SearchBox | Wid::PaletteField | Wid::PathField | Wid::RenameField | Wid::Field(_) => {
                n.role = Role::Edit;
                n.invoke = false;
                if n.name.is_empty() {
                    n.name = match id {
                        Wid::PathField => "Address",
                        Wid::RenameField => "Rename",
                        Wid::Field(name) => name,
                        _ => "Search",
                    }.into();
                }
            }
            Wid::FilterClear(_) => n.name = "Clear search".into(),
            Wid::Zoom => {
                n.name = "Icon size".into();
                n.role = Role::Slider;
                n.value = ((self.here().view.icon - 48.0) * 100.0 / 208.0).to_string();
            }
            Wid::PaletteInto(_) => n.name = "Look inside".into(),
            Wid::PaletteUp => n.name = "Up one folder".into(),
            Wid::ToastClose(_) => n.name = "Dismiss notification".into(),
            Wid::Overflow => n.name = "More commands".into(),
            Wid::Minimize => n.name = "Minimize".into(),
            Wid::Maximize => n.name = "Maximize or restore".into(),
            Wid::CloseWindow => n.name = "Close window".into(),
            Wid::Act(_) if n.name.is_empty() => {
                if let Some(place) = self.place_of(id) { n.name = names.title(place); }
            }
            Wid::None | Wid::Solid | Wid::Scrim | Wid::Drag | Wid::Bar(_) | Wid::RowCheck(..) => return None,
            _ => {}
        }
        if n.name.is_empty() { n.name = tip.into(); }
        if n.name.is_empty() { return None }
        if n.role == Role::Slider { n.invoke = false; }
        if matches!(id, Wid::Act(_) | Wid::Menu(..)) { n.id = hash_of(&(context, id, &n.name)); }
        if matches!(id, Wid::PaletteRow(_)) { n.id = hash_of(&(context, id, &n.name, &n.value)); }
        Some(n)
    }

    // Only the topmost modal surface accepts input. Its scrim hides all earlier hits.
    fn surface(&self) -> (usize, Role, String) {
        let first = self.ui.hits.iter().rposition(|h| h.id == Wid::Scrim).map_or(0, |i| i + 1);
        if self.menu.is_some() { (first, Role::Menu, "Menu".into()) }
        else if self.palette.is_some() { (first, Role::List, "Search results".into()) }
        else if let Some(d) = self.dialogs.last() { (first, Role::Dialog, d.title.clone()) }
        else { (first, Role::Group, self.title()) }
    }

    pub fn spoken(&self) -> Snapshot {
        let (first, role, name) = self.surface();
        let context = hash_of(&("surface", &name));
        let mut out = Snapshot { title: self.title(), ..Default::default() };
        let (w, h) = self.ui.c.size();
        let all = Rect::new(0.0, 0.0, w, h);
        let mut seen = FxSet::default();
        let keyboard = self.keyboard();
        let panel = self.ui.hits[first..].iter().find(|h| h.id == Wid::Solid).map_or(all, |h| h.r);
        if role != Role::Group {
            out.nodes.push(Node { id: context, role, name, enabled: true, rect: pixels(panel, self.ui.c.scale), ..Default::default() });
            out.focus = context;
        }
        let parent = if role == Role::Group { 0 } else { context };
        for hit in &self.ui.hits[first..] {
            let Some(mut n) = self.spoken_hit(hit, context) else { continue };
            if !seen.insert(n.id) { continue }
            if keyboard == hit.id { out.focus = n.id; }
            n.parent = parent;
            let container = match hit.id {
                Wid::Tab(_) => Some((Role::TabList, "Tabs", 0, Rect::new(0.0, 0.0, w, 44.0))),
                Wid::Side(_) | Wid::SideFold(_) => Some((Role::Tree, "Places", 0, self.side.area)),
                Wid::Row(side, _) | Wid::Group(side, _) | Wid::Head(side, _) =>
                    Some((Role::List, "Files", side, self.tabs[self.tab].panes[side as usize].area)),
                _ => None,
            };
            if let Some((kind, label, side, area)) = container {
                n.parent = hash_of(&(label, side));
                if seen.insert(n.parent) {
                    out.nodes.push(Node { id: n.parent, name: label.into(), role: kind, enabled: true, rect: pixels(area, self.ui.c.scale), ..Default::default() });
                }
            }
            out.nodes.push(n);
        }
        if let Some(s) = &self.ui.speech {
            for (index, n) in &s.text {
                if *index >= first { out.nodes.push(Node { parent, ..n.clone() }); }
            }
        }
        out
    }

    pub fn spoken_action(&mut self, key: u64, action: Do) {
        let (first, _, name) = self.surface();
        let context = hash_of(&("surface", &name));
        let Some((id, r, node)) = self.ui.hits[first..].iter().find_map(|hit| {
            let node = self.spoken_hit(hit, context)?;
            (node.enabled && node.id == key).then_some((hit.id, hit.r, node))
        }) else { return };
        if let Do::Expand(on) = action {
            if node.expanded == Some(on) { return }
            if let Wid::Menu(l, i) = id {
                if !on { return self.focus_menu_item(l as usize, i as usize, true) }
            }
        }
        let id = self.into_column(id);
        if self.dialogs.is_empty() && matches!(id, Wid::Act(_) | Wid::Slide(_) | Wid::Field(_)) {
            if let Some(side) = super::page::side_of(&self.tabs[self.tab].panes, r.cx(), r.cy()) {
                self.activate(side);
            }
        }
        if let Wid::Row(side, pos) = id {
            self.activate(side);
            self.focus = Focus::Files;
            let p = self.here_mut();
            if pos as usize >= p.len() { return }
            if action == Do::Focus { p.cursor = Some(pos as usize); }
            else { p.pick_only(pos as usize); }
            p.reveal();
            if action == Do::Press { self.run(Cmd::Open); }
            return;
        }
        if let Do::Slide(v) = action {
            let v = v.clamp(0.0, 1.0) as f32;
            match id {
                Wid::Slide(i) => self.slide_to(i, r.x + 7.0 + v * (r.w - 14.0), r.cy()),
                Wid::Zoom => self.set_view(|view| view.icon = (48.0 + v * 208.0).round()),
                _ => {}
            }
            return;
        }
        if node.role == Role::Edit || action == Do::Focus {
            self.ui.show_focus = true;
            self.ui.focus = id;
            match id {
                Wid::Field(name) => self.focus_field(name),
                Wid::SearchBox => { self.focus = Focus::Filter; self.on_rows = false; }
                Wid::PaletteField => self.focus = Focus::Palette,
                Wid::PathField => self.focus = Focus::Path,
                Wid::RenameField => self.focus = Focus::Rename,
                Wid::Side(i) | Wid::SideFold(i) => { self.focus = Focus::Side; self.side.at = i as usize; }
                Wid::Menu(l, i) => self.focus_menu_item(l as usize, i as usize, false),
                Wid::PaletteRow(i) => if let Some(p) = &mut self.palette { p.focus_result(i as usize); },
                Wid::Act(_) | Wid::Slide(_) => { self.focus = Focus::Form; self.show_stop(); }
                _ => {}
            }
            if let Do::Type(value) = action {
                if let Some((f, _)) = self.field_of(id) {
                    f.select_all();
                    f.insert(&value);
                    self.field_changed(id);
                }
            }
            return;
        }
        match id {
            Wid::Tab(i) => self.show_tab(i as usize),
            Wid::PaletteRow(i) if action == Do::Select => if let Some(p) = &mut self.palette { p.focus_result(i as usize); },
            _ => self.click(id, Default::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Dialog, menu::Item};
    use crate::ui::glyph;
    use std::fs;
    use std::time::Duration;

    fn frame(app: &mut App, name: &str) -> Snapshot {
        for _ in 0..3 { app.frame(1280, 800, 1.0, app.ui.now + 0.2); }
        let snap = app.spoken();
        let mut seen = FxSet::default();
        for n in &snap.nodes {
            assert!(!n.name.is_empty() || n.role == Role::Group);
            assert!(n.parent == 0 || seen.contains(&n.parent));
            assert!(n.id != 0 && seen.insert(n.id));
        }
        let names: Vec<_> = snap.nodes.iter().filter(|n| n.parent != 0 || name != "folder")
            .filter(|n| !matches!(n.role, Role::TreeItem | Role::Tab))
            .map(|n| n.name.as_str()).collect();
        println!("{name} = {}", names.join(" | "));
        snap
    }

    fn find<'a>(s: &'a Snapshot, name: &str) -> &'a Node {
        s.nodes.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("missing {name}"))
    }

    #[test]
    fn spoken_controls() {
        let dir = std::env::temp_dir().join(format!("sift-voice-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for name in ["a.txt", "b.txt"] { fs::write(dir.join(name), "abc").unwrap(); }
        let mut app = App::new(Default::default(), || {}, true);
        app.add_tab(vec![Place::Folder(dir.clone())], true);
        while app.here().len() != 2 { app.work.wait(Duration::from_secs(4)).unwrap()(&mut app); }
        assert!(app.ui.speech.is_none());
        app.ui.speech = Some(Default::default());
        let first = frame(&mut app, "folder");
        let id = find(&first, "a.txt").id;
        app.spoken_action(id, Do::Select);
        let snap = frame(&mut app, "folder");
        let a = find(&snap, "a.txt");
        assert_eq!(snap.focus, id);
        assert_eq!(a.selected, Some(true));
        assert_eq!(a.place, Some((1, 2)));
        assert!(a.value.contains("3 bytes"));
        app.sort_by(Column::Name, Some(true));
        let sorted = frame(&mut app, "folder");
        assert_eq!(find(&sorted, "a.txt").id, id);
        assert_eq!(find(&sorted, "a.txt").place, Some((2, 2)));
        app.spoken_action(id, Do::Focus);
        assert_eq!(app.here().cursor, Some(1));
        let search = sorted.nodes.iter().find(|n| n.role == Role::Edit).unwrap();
        app.spoken_action(search.id, Do::Type("a.txt".into()));
        frame(&mut app, "folder");
        assert_eq!(app.here().len(), 1);
        app.speak_frame();
        frame(&mut app, "folder");
        assert!(app.speak_frame().unwrap().1.contains(&"1 result".into()));
        app.spoken_action(search.id, Do::Type(String::new()));
        frame(&mut app, "folder");
        app.open_menu(vec![Item::plain("Copy", |_| {}).on(true), Item::plain("Paste", |_| {}).off(true),
            Item::sub("More", glyph::MORE, vec![Item::plain("Details", |_| {})])], Rect::new(50.0, 80.0, 20.0, 20.0), Wid::None);
        let menu = frame(&mut app, "menu");
        assert!(!find(&menu, "Paste").enabled);
        assert_eq!(find(&menu, "Copy").checked, Some(true));
        app.spoken_action(find(&menu, "More").id, Do::Expand(true));
        let sub = frame(&mut app, "submenu");
        assert_eq!(find(&sub, "More").expanded, Some(true));
        app.menu = None;
        app.open_dialog(Dialog::new("Connect", glyph::LINK, |app| {
            app.f_field("Password", "pass", "");
            app.f_switch("Remember", "", false, |_| {});
            app.f_slider("Size", "", "50", 0.5, |a, v| a.form.set("slider", &format!("{v:.1}")));
        }).secret("pass").ok("Continue", |_| {}));
        let dialog = frame(&mut app, "dialog");
        assert_eq!(find(&dialog, "Connect").role, Role::Dialog);
        assert_eq!(find(&dialog, "Remember").checked, Some(false));
        let password = find(&dialog, "Password").id;
        app.spoken_action(password, Do::Type("example".into()));
        assert_eq!(app.form.text("pass"), "example");
        assert!(find(&frame(&mut app, "dialog"), "Password").value.is_empty());
        app.spoken_action(find(&dialog, "Size").id, Do::Slide(0.8));
        assert_eq!(app.form.text("slider"), "0.8");
        app.dismiss_dialog();
        app.open_settings(3);
        let settings = frame(&mut app, "settings");
        assert_eq!(find(&settings, "Git status").checked, Some(true));
        app.toast(glyph::INFO, "Finished");
        frame(&mut app, "toast");
        assert!(app.speak_frame().unwrap().1.contains(&"Finished".into()));
        let job = app.own_job("Transfer", glyph::COPY, Default::default());
        let tasks = frame(&mut app, "job");
        assert_eq!(find(&tasks, "Transfer").role, Role::Progress);
        app.end_job(job);
        assert!(app.speak_frame().unwrap().1.contains(&"Transfer finished".into()));
        drop(app);
        fs::remove_dir_all(dir).unwrap();
    }
}
