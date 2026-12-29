//! Letters on everything that can be pressed, for doing it without a mouse. Tapping Alt shows
//! them, and typing one presses what it is on.

use gfx::{Align, Family, FxSet, Rect, Style};

use super::input::{Mods, Mouse};
use super::App;
use crate::cmd::{Cmd, Key};
use crate::ui::Wid;

/// Every letter, starting with those under the fingers.
const ORDER: &str = "asdfghjklqwertyuiopzxcvbnm";
/// Every letter, starting with those that few names begin with. The first ones start pairs.
const STARTS: &str = "jxzqkyvwuhgliopnmbtcrefdsa";

#[derive(Default)]
pub struct Letters {
    /// What can be pressed, and what to type for it. Found with the next frame, when everything is
    /// where it belongs.
    marks: Option<Vec<(Wid, String)>>,
    typed: String,
}

/// Whether something can be pressed, and does more than a plain key does anyway.
fn pressable(id: Wid) -> bool {
    use Wid::*;
    !matches!(
        id,
        None | Solid
            | Scrim
            | Drag
            | Minimize
            | Maximize
            | CloseWindow
            | TabClose(_)
            | SideBlank
            | SideEdge
            | Blank(_)
            | StripBlank(..)
            | StripEdge(..)
            | HeadEdge(..)
            | PaneEdge
            | PreviewEdge
            | Bar(_)
            | Grip(..)
            | Slide(_)
            | Zoom
            | RowCheck(..)
            | Look(0)
            | Note(_, 0)
            | Shelf(20_001 | 20_002)
    )
}

/// Who gets to choose a letter first. Places are what people go to most. What there is a lot of
/// comes last and gets two letters, so that one is enough for the rest.
fn turn(id: Wid) -> u8 {
    use Wid::*;
    match id {
        Side(_) => 0,
        Row(..) | Strip(..) | Group(..) | Head(..) | Crumb(..) | CrumbNext(..) | SideFold(_) | LookRow(_) | Link(_) | Tick(_) | Swatch(..) | PaletteRow(_) | PaletteInto(_) => LAST,
        _ => 1,
    }
}

const LAST: u8 = 2;

/// Finds something to type for everything, none of which is the beginning of another. Names, unless
/// there are a lot of them, get a single letter that is easy to remember. They come with their turn.
fn codes(names: &[(u8, &str)]) -> Vec<String> {
    let n = names.len();
    // Every letter that starts pairs makes room for 26 and costs one.
    let pairs = (0..26).find(|p| 26 - p + p * 26 >= n).unwrap_or(26);
    let starts: Vec<char> = STARTS.chars().take(pairs).collect();
    let mut free: Vec<char> = ORDER.chars().filter(|c| !starts.contains(c)).collect();
    let mut out = vec![String::new(); n];
    let passes = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (LAST, 2)];
    for (turn, pass) in passes {
        for (o, (_, name)) in out.iter_mut().zip(names).filter(|(o, n)| o.is_empty() && n.0 == turn) {
            let low = name.to_lowercase();
            let pick = match pass {
                // The first letter of a word in it, or any other letter, or whatever is left.
                0 => low.split(|c: char| !c.is_alphanumeric()).filter_map(|w| w.chars().next()).find(|c| free.contains(c)),
                1 => low.chars().find(|c| free.contains(c)),
                _ => free.first().copied(),
            };
            if let Some(c) = pick {
                free.retain(|f| *f != c);
                o.push(c);
            }
        }
    }
    let mut rest = starts.iter().flat_map(|a| ORDER.chars().map(move |b| format!("{a}{b}")));
    out.iter_mut().filter(|o| o.is_empty()).for_each(|o| *o = rest.next().unwrap_or_default());
    out
}

impl App {
    /// Shows the letters, or puts them away.
    pub fn toggle_letters(&mut self) {
        self.letters = if self.letters.is_some() { None } else { Some(Letters::default()) };
    }

    fn make_marks(&mut self) {
        if self.letters.as_ref().is_none_or(|l| l.marks.is_some()) {
            return;
        }
        let menu = self.menu.is_some();
        let mut seen: FxSet<Wid> = FxSet::default();
        // Whatever is covered can't be reached by a mouse either.
        let mut all: Vec<(Wid, String)> = (self.ui.hits.iter())
            .filter(|h| pressable(h.id) && (!menu || matches!(h.id, Wid::Menu(..) | Wid::Swatch(..))) && seen.insert(h.id) && self.point_on(h.id).is_some())
            .map(|h| (h.id, self.called(h.id, h.tip.as_deref())))
            .collect();
        let tab = |id: Wid| if let Wid::Tab(i @ 0..9) = id { Some((id, (i + 1).to_string())) } else { None };
        let mut marks: Vec<(Wid, String)> = all.iter().filter_map(|(id, _)| tab(*id)).collect();
        all.retain(|(id, _)| tab(*id).is_none());
        let names: Vec<(u8, &str)> = all.iter().map(|(id, n)| (turn(*id), n.as_str())).collect();
        marks.extend(all.iter().map(|a| a.0).zip(codes(&names)).filter(|m| !m.1.is_empty()));
        if let Some(l) = &mut self.letters {
            l.marks = Some(marks);
        }
    }

    /// What something is called, for finding a letter that fits.
    fn called(&self, id: Wid, tip: Option<&str>) -> String {
        match id {
            Wid::Do(c) => c.title().into(),
            Wid::Side(i) => self.side.rows.get(i as usize).map(|r| r.title.clone()).unwrap_or_default(),
            Wid::PathBlank(_) => "Address".into(),
            Wid::SearchBox => "Search".into(),
            _ => tip.unwrap_or_default().into(),
        }
    }

    /// Where something can be pressed, unless it is covered.
    fn point_on(&self, id: Wid) -> Option<(f32, f32)> {
        // Of a row at the edge of a list there can be too little to see.
        let r = self.ui.rect_of(id).filter(|r| r.h > 12.0)?;
        [r.cx(), r.x + r.w * 0.2, r.x + r.w * 0.8, r.x + 4.0, r.right() - 4.0].into_iter().map(|x| (x, r.cy())).find(|p| self.ui.at(p.0, p.1) == id)
    }

    /// A key while the letters are shown. Returns whether that was all it was for.
    pub fn letters_key(&mut self, k: Key) -> bool {
        self.make_marks();
        let Some(l) = &mut self.letters else { return false };
        let ch = match k.code {
            0x41..=0x5a => k.code as u8 as char,
            0x30..=0x39 => k.code as u8 as char,
            // On the number pad.
            0x60..=0x69 => (k.code as u8 - 0x30) as char,
            0x08 if l.typed.pop().is_some() => return true,
            _ => ' ',
        };
        if ch == ' ' || k.ctrl || k.alt {
            self.letters = None;
            // Escape only puts them away. Any other key does what it always does.
            return k.code == 0x1b;
        }
        l.typed.push(ch.to_ascii_lowercase());
        let marks = l.marks.as_deref().unwrap_or_default();
        if let Some(id) = marks.iter().find(|m| m.1 == l.typed).map(|m| m.0) {
            self.letters = None;
            self.press(id, Mods { ctrl: k.shift, ..Default::default() });
        } else if !marks.iter().any(|m| m.1.starts_with(&l.typed)) {
            self.letters = None;
        }
        true
    }

    /// Does what a click on something would do.
    fn press(&mut self, id: Wid, m: Mods) {
        if let Wid::Row(side, pos) = id {
            let p = &self.tabs[self.tab].panes[side as usize];
            if !m.ctrl && p.picked.count == 1 && (pos as usize) < p.len() && p.is_picked(pos as usize) {
                self.activate(side);
                return self.run(Cmd::Open);
            }
        }
        let Some((x, y)) = self.point_on(id) else { return };
        self.mouse_down(Mouse::Left, x, y, 1, m);
        self.mouse_up(Mouse::Left, x, y, m);
        // The real one is somewhere else.
        self.ui.mouse = None;
        self.ui.hot = Wid::None;
        self.ui.show_focus = true;
    }

    pub fn draw_letters(&mut self) {
        self.make_marks();
        let Some(l) = &self.letters else { return };
        let ui = &mut self.ui;
        let (w, h) = ui.c.size();
        let f = Style::new(Family::Ui, 11.0, 700);
        let (fill, ink, edge) = (ui.t.accent, ui.t.on_accent, ui.t.raised);
        for (id, keys) in l.marks.iter().flatten().filter(|m| m.1.starts_with(&l.typed)) {
            let Some(r) = ui.rect_of(*id) else { continue };
            let say = keys.to_uppercase();
            let (done, left) = say.split_at(l.typed.len());
            let (before, tw) = (ui.c.measure(done, f), ui.c.measure(&say, f));
            let (bw, bh) = ((tw + 9.0).max(17.0).round(), 17.0);
            // Below small buttons, over the edge of anything wide, and beside the words of a setting:
            // what they belong to should still be readable.
            let (x, y) = match id {
                _ if r.w < 110.0 => (r.cx() - bw * 0.5, r.bottom() - bh * 0.4),
                Wid::Act(_) if r.h > 34.0 && r.w > 240.0 => (r.x - bw - 1.0, r.cy() - bh * 0.5),
                _ => (r.x - bw + 7.0, r.cy() - bh * 0.5),
            };
            let b = Rect::new(x.clamp(1.0, w - bw - 1.0).round(), y.clamp(1.0, h - bh - 1.0).round(), bw, bh);
            ui.c.round(Rect::new(b.x - 1.0, b.y - 1.0, b.w + 2.0, b.h + 2.0), 6.0, edge);
            ui.c.round(b, 5.0, fill);
            let x = b.x + (bw - tw) * 0.5;
            ui.c.text(done, Rect::new(x, b.y, before + 1.0, bh), f, Align::Left, ink.a(0.5));
            ui.c.text(left, Rect::new(x + before, b.y, tw - before + 1.0, bh), f, Align::Left, ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_easy_to_remember_and_never_in_each_others_way() {
        let c = codes(&[(1, "Copy"), (0, "Home"), (0, "Recycle Bin"), (0, "Desktop"), (0, "Downloads"), (0, "Documents"), (LAST, "x.txt")]);
        // Two with the same first letter take the next one in their name, and buttons take turns
        // after places.
        assert_eq!(c[..6], ["p", "h", "r", "d", "o", "c"]);
        assert_eq!(c[6].len(), 1, "there is room for everything");

        for n in [1, 26, 27, 51, 80, 200, 676, 700] {
            let names: Vec<(u8, &str)> = (0..n).map(|i| (if i > 15 { LAST } else { 1 }, "Some name")).collect();
            let c = codes(&names);
            let used: Vec<&String> = c.iter().filter(|c| !c.is_empty()).collect();
            assert_eq!(used.len(), n.min(676), "{n}");
            assert!(c.iter().take(16).all(|c| c.len() == 1 || n > 600), "{n}");
            for a in &used {
                assert_eq!(used.iter().filter(|b| b.starts_with(a.as_str())).count(), 1, "{a} of {n}");
            }
        }
    }
}
