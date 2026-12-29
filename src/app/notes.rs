//! Notes people write about files and folders. They are kept with the settings and never put into
//! the folders themselves, so nobody else gets to see them by accident.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gfx::{hash_of, Align, Color, FxMap, Rect};
use syntax::markdown;

use super::dialog::Dialog;
use super::doc::Doc;
use super::menu::Do;
use super::place::Place;
use super::run::path_key;
use super::App;
use crate::cmd::Cmd;
use crate::ui::area::Writes;
use crate::ui::wid::Bar;
use crate::ui::{glyph, Field, Scroll, Wid};

/// What the parts of a card are, in `Wid::Note(card, part)`.
const BODY: u8 = 0;
const EDIT: u8 = 1;
const FOLD: u8 = 2;

/// Marks the note of a folder as folded, among the other things that are.
const FOLDED: &str = "note:";

struct Card {
    path: PathBuf,
    made: u64,
    doc: Doc,
    scroll: Scroll,
    area: Rect,
    /// Whether it was drawn in this frame.
    seen: bool,
}

/// The cards that are on screen: one above each list, and one in the preview pane.
#[derive(Default)]
pub struct Notes {
    cards: [Option<Card>; 3],
    /// What was typed when the editor was closed without saving, by path.
    draft: Option<(String, String)>,
    /// How the names of things with a note are really written, as notes are kept by names in small letters.
    real: FxMap<String, PathBuf>,
}

/// The card in the preview pane.
pub const IN_PREVIEW: u8 = 2;

impl Notes {
    /// Before a frame.
    pub fn begin(&mut self) {
        self.cards.iter_mut().flatten().for_each(|c| c.seen = false);
    }
    /// Things have other names now.
    pub fn renamed(&mut self) {
        self.real.clear();
    }
    /// After one: what isn't shown any more isn't kept.
    pub fn end(&mut self) {
        for c in &mut self.cards {
            c.take_if(|c| !c.seen);
        }
    }
    pub fn scroll(&mut self, card: u8) -> Option<(&mut Scroll, Rect)> {
        self.cards.get_mut(card as usize)?.as_mut().map(|c| (&mut c.scroll, c.area))
    }
    /// The card at a point, if it has more in it than it shows.
    pub fn at(&mut self, x: f32, y: f32) -> Option<&mut Scroll> {
        self.cards.iter_mut().flatten().find(|c| c.area.contains(x, y) && c.scroll.max() > 0.5).map(|c| &mut c.scroll)
    }
}

/// Markdown runs lines together. In a note, a new line is meant as one.
fn with_breaks(text: &str) -> String {
    let lines = note::parse(text);
    let plain = |i: usize| lines.get(i).is_some_and(|l| l.block == note::Block::Text);
    let mut out = String::with_capacity(text.len() + 16);
    for (i, l) in text.lines().enumerate() {
        // "[ ] Call them" is a to-do too, without the dash that Markdown wants.
        let start = l.len() - l.trim_start().len();
        if matches!(lines.get(i).map(|l| &l.block), Some(note::Block::Todo(_))) && l[start..].starts_with('[') {
            out.push_str(&l[..start]);
            out.push_str("- ");
            out.push_str(&l[start..]);
        } else {
            out.push_str(l);
        }
        if plain(i) && plain(i + 1) {
            out.push_str("  ");
        }
        out.push('\n');
    }
    out
}

/// The to-dos in a note that are still open, as "2 to do".
fn left_to_do(text: &str) -> String {
    match note::todos(text) {
        (0, 0) => String::new(),
        (0, _) => "All done".into(),
        (n, _) => format!("{n} to do"),
    }
}

impl App {
    pub fn note_of(&self, path: &Path) -> Option<&str> {
        self.cfg.notes.get(&path_key(path)).map(String::as_str)
    }

    fn is_folded(&self, key: &str) -> bool {
        self.cfg.folded.iter().any(|f| f.strip_prefix(FOLDED) == Some(key))
    }

    /// The command: the note on what is selected, or on the open folder.
    pub fn note_here(&mut self) {
        let mut paths = if self.here().on_disk() { self.paths_or_here() } else { Vec::new() };
        match paths.pop() {
            Some(p) if paths.is_empty() => self.edit_note(p),
            Some(_) => self.toast(glyph::NOTE, "Select one file or folder to write a note on it"),
            None => self.toast(glyph::NOTE, "Notes can only be written on files and folders on this PC"),
        }
    }

    pub fn edit_note(&mut self, path: PathBuf) {
        let key = path_key(&path);
        let old = self.cfg.notes.get(&key).cloned().unwrap_or_default();
        let text = match self.notes.draft.take_if(|(k, _)| *k == key) {
            Some((_, t)) => t,
            _ => old.clone(),
        };
        let title = format!("Note on {}", self.names().title(&Place::Folder(path.clone())));
        let (a, b, c, had) = (path.clone(), path.clone(), path, !old.is_empty());
        let mut d = Dialog::new(title, glyph::NOTE, App::note_editor)
            .area("note", &text, Writes::Notes)
            .wide(600.0)
            .ok("Save", move |app| {
                let text = app.said("note");
                app.set_note(&a, &text);
            })
            .dismissed(move |app| {
                let text = app.said("note");
                if text.trim() == old.trim() {
                    return;
                }
                app.notes.draft = Some((key.clone(), text));
                let path = b.clone();
                app.toast_with(glyph::NOTE, "The note wasn\u{2019}t saved", "Open it again", move |app| app.edit_note(path.clone()));
            });
        if had {
            d = d.other("Remove the note", move |app| app.set_note(&c, ""));
        }
        self.open_dialog(d);
    }

    fn note_editor(&mut self) {
        let tools: [(char, &str, fn(&mut Field)); 5] = [
            (glyph::TEXT, "Heading", |f| f.begin_with("# ")),
            (glyph::BOLD, "Bold (Ctrl+B)", |f| f.wrap_in("**")),
            (glyph::ITALIC, "Italic (Ctrl+I)", |f| f.wrap_in("*")),
            (glyph::LIST, "List", |f| f.begin_with("- ")),
            (glyph::TASKS, "To-do", |f| f.begin_with("- [ ] ")),
        ];
        let mut r = self.form.take(30.0);
        for (ch, tip, run) in tools {
            let b = r.cut_left(32.0).center(29.0, 28.0);
            let id = self.on(move |app| {
                let now = app.ui.now;
                if let Some(f) = app.form.fields.get_mut("note") {
                    run(f);
                    f.touched = now;
                }
                app.ui.focus = Wid::Field("note");
            });
            self.ui.icon_button(id, b, ch, 14.0, tip, true, false);
            self.ui.focus_ring(id, b, 6.0);
        }
        self.f_gap(6.0);
        let h = (self.ui.c.size().1 - 330.0).clamp(120.0, 280.0);
        let r = self.form.take(h);
        self.area_in(r, "note", "What is this for? What is left to do?", Writes::Notes, syntax::lang("md", "", ""));
        self.f_gap(8.0);
        let r = self.form.take(18.0);
        let c = self.ui.t.text3;
        self.ui.small("Kept with Sift\u{2019}s settings, not in the folder. Ctrl+Enter saves.", r, c);
        self.f_gap(4.0);
    }

    pub fn set_note(&mut self, path: &Path, text: &str) {
        let key = path_key(path);
        let text = note::without_empty_end(text);
        let old = if text.is_empty() { self.cfg.notes.remove(&key) } else { self.cfg.notes.insert(key.clone(), text.to_string()) };
        if let (true, Some(old)) = (text.is_empty(), old) {
            self.cfg.folded.retain(|f| f.strip_prefix(FOLDED) != Some(&key));
            let path = path.to_path_buf();
            self.toast_with(glyph::NOTE, "Note removed", "Undo", move |app| {
                if app.note_of(&path).is_none() {
                    app.set_note(&path, &old);
                } else {
                    app.warn("There is a newer note here, so it was left alone");
                }
            });
        }
        self.remark();
    }

    /// Ticks a to-do, or takes the tick away again.
    pub fn tick_task(&mut self, key: &str, line: usize) {
        if let Some(new) = self.cfg.notes.get(key).and_then(|t| note::toggle(t, line)) {
            self.cfg.notes.insert(key.into(), new);
            self.changed();
        }
    }

    pub fn note_click(&mut self, card: u8, part: u8) {
        let Some(c) = self.notes.cards.get(card as usize).and_then(Option::as_ref) else { return };
        let path = c.path.clone();
        match part {
            EDIT => self.edit_note(path),
            FOLD => {
                let key = path_key(&path);
                let was = self.is_folded(&key);
                self.cfg.folded.retain(|f| f.strip_prefix(FOLDED) != Some(&key));
                if !was {
                    self.cfg.folded.push(format!("{FOLDED}{key}"));
                }
                self.changed();
            }
            _ => {}
        }
    }

    /// A tick in one of the cards, as numbered by [`Doc::card`].
    pub fn note_tick(&mut self, n: u32) {
        let (card, line) = super::doc::tick_of(n);
        let Some(c) = card.checked_sub(1).and_then(|i| self.notes.cards[i as usize].as_ref()) else { return };
        let key = path_key(&c.path);
        self.tick_task(&key, line);
    }

    /// A link in one of the cards: where it leads, and which folder it starts from.
    pub fn note_link(&self, n: u16) -> Option<(String, PathBuf)> {
        let (card, i) = super::doc::link_of(n);
        let c = self.notes.cards.get(card.checked_sub(1)? as usize)?.as_ref()?;
        let dir = card - 1 != IN_PREVIEW || self.look.now.as_ref().filter(|v| v.of.disk() == Some(&c.path))?.of.dir;
        Some((c.doc.link(i)?.to_string(), if dir { c.path.clone() } else { c.path.parent()?.into() }))
    }

    /// Shows the note on something at the top of `r`. Returns how much room it took.
    pub fn draw_note(&mut self, card: u8, path: &Path, r: Rect, most: f32) -> f32 {
        let key = path_key(path);
        let Some(text) = self.cfg.notes.get(&key).cloned() else { return 0.0 };
        let folded = card != IN_PREVIEW && (self.is_folded(&key) || most < 70.0);
        let dark = self.ui.t.dark;
        let (link, edge) = (self.ui.t.link, self.ui.t.border);
        let (fill, line) = (link.a(if dark { 0.09 } else { 0.06 }), edge.mix(link, 0.35));
        let made = hash_of(&(&key, &text));
        let old = self.notes.cards[card as usize].take();
        let mut c = match old {
            Some(c) if c.made == made => c,
            old => {
                let mut doc = Doc::new(markdown::parse(&with_breaks(&text)));
                doc.card = card + 1;
                // Ticking something changes the text, which shouldn't jump back to the top.
                let scroll = old.filter(|c| c.path == path).map(|c| c.scroll).unwrap_or_default();
                Card { path: path.into(), made, doc, scroll, area: Rect::default(), seen: true }
            }
        };
        c.seen = true;
        let place = Rect::new(r.x + 8.0, r.y + 8.0, r.w - 16.0, 0.0);
        let (left, right) = (34.0, if card == IN_PREVIEW { 38.0 } else { 66.0 });
        let wide = (place.w - left - right).clamp(60.0, 740.0).round();
        let high = if folded {
            34.0
        } else {
            let f = self.ui.f;
            c.doc.fit(&mut self.ui.c, &f, wide);
            (c.doc.height + 18.0).max(36.0).min(most - 8.0)
        };
        let b = Rect { h: high.round(), ..place };
        let body = Wid::Note(card, if folded { FOLD } else { BODY });
        self.ui.c.round(b, 8.0, fill);
        self.ui.c.stroke(b, 8.0, line);
        self.ui.hit(body, b);
        if folded {
            self.ui.wash(body, b, 8.0);
        }
        self.ui.c.icon(glyph::NOTE, Rect::new(b.x + 2.0, b.y + 1.0, 32.0, 32.0), 13.0, link);
        c.area = b;
        if folded {
            let small = self.ui.f.small;
            let (c1, c3) = (self.ui.t.text2, self.ui.t.text3);
            let mut t = Rect::new(b.x + left, b.y, b.w - left - right, b.h);
            let left = left_to_do(&text);
            if !left.is_empty() && t.w > 200.0 {
                let w = self.ui.c.measure(&left, small);
                let q = t.cut_right(w + 4.0);
                self.ui.c.text(&left, q, small, Align::Left, c3);
                t.cut_right(12.0);
            }
            self.ui.c.text(&note::first_words(&text, 160), t, small, Align::Left, c1);
        } else {
            let inside = b.inset(0.0, 1.0);
            c.scroll.step(&mut self.ui, c.doc.height + 16.0, inside.h);
            self.ui.c.push_clip(inside);
            c.doc.paint(&mut self.ui, (b.x + left, (b.y + 8.0 - c.scroll.at).round()), true);
            self.ui.c.pop_clip();
        }
        let mut at = b.right() - 4.0;
        let mut button = |app: &mut App, part: u8, ch: char, size: f32, tip: &str| {
            let q = Rect::new(at - 28.0, b.y + 4.0, 26.0, 26.0);
            at -= 28.0;
            app.ui.icon_button(Wid::Note(card, part), q, ch, size, tip, true, false);
        };
        if card != IN_PREVIEW {
            button(self, FOLD, if folded { glyph::DOWN } else { glyph::CHEVRON_UP }, 10.0, if folded { "Show all of the note" } else { "Fold the note" });
        }
        button(self, EDIT, glyph::EDIT, 12.0, "Edit the note");
        if !folded {
            c.scroll.bar(&mut self.ui, Wid::Bar(Bar::Note(card)), b);
        }
        self.notes.cards[card as usize] = Some(c);
        high.round() + 8.0
    }

    /// The menu entry for what is selected or open.
    pub fn note_item(&self, path: Option<&Path>) -> super::menu::Item {
        let has = path.is_some_and(|p| self.note_of(p).is_some());
        super::menu::Item { label: if has { "Edit the note\u{2026}" } else { "Add a note\u{2026}" }.into(), ..self.item(Cmd::Note) }
    }

    // On the start page

    /// Something with a note, by the name it has on the drive. That comes a moment later.
    fn noted(&mut self, key: &str) -> PathBuf {
        if let Some(p) = self.notes.real.get(key) {
            return p.clone();
        }
        let (path, key) = (PathBuf::from(key), key.to_string());
        self.notes.real.insert(key.clone(), path.clone());
        let p = path.clone();
        self.work.run(move || crate::sys::list::real_name(&p), move |app, real| {
            app.notes.real.insert(key, real);
        });
        path
    }

    /// What is left to do in all notes: where it is, on which line, and what.
    pub fn all_to_do(&self) -> Vec<(String, usize, String)> {
        self.cfg.notes.iter().flat_map(|(k, t)| note::open_todos(t).into_iter().map(move |(line, s)| (k.clone(), line, s))).collect()
    }

    /// Rows of the start page with what is left to do. `most` of them, and how many there are.
    pub fn draw_to_do(&mut self, list: &[(String, usize, String)]) {
        for (key, line, what) in list {
            let r = self.form.take(36.0);
            let (line, path) = (*line, PathBuf::from(key));
            let k = key.clone();
            let tick: Do = Rc::new(move |app: &mut App| {
                app.tick_task(&k, line);
                let k = k.clone();
                app.toast_with(glyph::CHECK, "Done", "Undo", move |app| app.tick_task(&k, line));
            });
            let go = path.clone();
            let id = self.on(move |app| app.go_to_noted(&go));
            self.ui.hit_with(id, r, crate::ui::Cursor::Arrow, Some(&path.to_string_lossy()));
            self.ui.wash(id, r, 8.0);
            self.ui.focus_ring(id, r, 8.0);
            let b = Rect::new(r.x + 8.0, r.y, 20.0, r.h);
            let id = self.on_do(tick);
            self.ui.hit_with(id, b, crate::ui::Cursor::Hand, Some("Mark as done"));
            let c = Color::mix(self.ui.t.text3, self.ui.t.link, self.ui.glow(id));
            self.ui.c.stroke_w(b.center(16.0, 16.0), 5.0, 1.4, gfx::Corners::ALL, c);
            self.ui.focus_ring(id, b.center(22.0, 22.0), 6.0);
            let at = Place::Folder(self.noted(key));
            let name = self.names().title(&at);
            let (body, small, c1, c3) = (self.ui.f.body, self.ui.f.small, self.ui.t.text, self.ui.t.text3);
            let mut t = Rect::new(r.x + 38.0, r.y, r.w - 50.0, r.h);
            let w = self.ui.c.measure(&name, small).min(t.w * 0.4);
            let q = t.cut_right(w + 2.0);
            self.ui.c.text(&name, q, small, Align::Right, c3);
            t.cut_right(14.0);
            self.ui.c.text(what, t, body, Align::Left, c1);
        }
    }

    pub fn go_to_noted(&mut self, path: &Path) {
        self.go_where(path.into(), "It isn\u{2019}t there any more. Its note is still kept.");
    }

    /// Goes into a folder, or to a file in its folder. `gone` is what to say when it isn't there.
    pub fn go_where(&mut self, path: PathBuf, gone: &'static str) {
        let run = super::load::Run::current(self.here());
        self.work.run(
            move || {
                let dir = std::fs::metadata(&path).map_err(fileops::Error::from)?.is_dir();
                Ok((crate::sys::list::real_name(&path), dir))
            },
            move |app, found| {
                // Somebody went on in the meantime.
                if !run.is_of(app.here()) {
                    return;
                }
                match found {
                    Ok((path, dir)) => {
                        app.look.open = false;
                        if dir { app.go(Place::Folder(path)) } else { app.reveal(&path) }
                    }
                    Err(fileops::Error::NotFound) => app.warn(gone),
                    Err(e) => app.warn(e.to_string()),
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_note() {
        let mut s = super::super::stage::Stage::new("draft-note", &["one", "two"]);
        let one = s.1.join("one");
        s.0.edit_note(one.clone());
        s.0.form.set("note", "unfinished");
        s.0.dismiss_dialog();
        s.0.edit_note(s.1.join("two"));
        s.0.form.set("note", "saved");
        s.0.accept_dialog();
        s.0.edit_note(one);
        assert_eq!(s.0.form.text("note"), "unfinished");
    }

    #[test]
    fn newer_note() {
        let mut s = super::super::stage::Stage::new("newer-note", &["one"]);
        let p = s.1.join("one");
        s.0.set_note(&p, "old");
        s.0.set_note(&p, "");
        let undo = s.0.next_id;
        s.0.set_note(&p, "new");
        s.0.toast_action(undo);
        assert_eq!(s.0.note_of(&p), Some("new"));
    }

    #[test]
    fn late_navigation() {
        let mut s = super::super::stage::Stage::new("note-go", &["dir/file"]);
        s.0.go_to_noted(&s.1.join("dir"));
        assert_eq!(s.0.here().place, Place::Folder(s.1.clone()));
        s.0.go(Place::Home);
        s.settle();
        assert_eq!(s.0.here().place, Place::Home);
    }

    #[test]
    fn new_lines_stay_new_lines() {
        assert_eq!(with_breaks("one\ntwo\n\nthree"), "one  \ntwo\n\nthree\n");
        assert_eq!(with_breaks("# Head\ntext\n- item\nmore"), "# Head\ntext\n- item\nmore\n");
        let code = "```\na\nb\n```";
        assert_eq!(with_breaks(code).trim_end(), code, "code is left alone");
        assert_eq!(with_breaks("[ ] one\n  [x] two\n[link](x)\n- [ ] three"), "- [ ] one\n  - [x] two\n[link](x)\n- [ ] three\n");
        // Ticks go by line, so there must be as many as before.
        let text = "a\nb\n\n- [ ] c";
        assert_eq!(with_breaks(text).lines().count(), text.lines().count());
    }

    #[test]
    fn what_is_left_is_counted() {
        assert_eq!(left_to_do("just words"), "");
        assert_eq!(left_to_do("- [ ] a\n- [x] b"), "1 to do");
        assert_eq!(left_to_do("- [x] b"), "All done");
    }
}
