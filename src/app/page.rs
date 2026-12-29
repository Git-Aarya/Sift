//! What pages have in common: they scroll as a whole, sit in the middle of a wide window, and
//! their parts can be reached with the arrow keys.

use gfx::{Color, Rect};

use super::menu::Item;
use super::pane::Pane;
use super::place::Place;
use super::thumbs::Art;
use super::App;
use crate::ui::wid::Bar;
use crate::ui::{glyph, Scroll, Ui, Wid};

/// Space between tiles.
pub const GAP: f32 = 10.0;

impl App {
    /// Draws the page a pane shows.
    pub fn draw_page(&mut self, side: u8, r: Rect) {
        let place = self.tabs[self.tab].panes[side as usize].place.clone();
        match place {
            Place::Settings(n) => self.draw_settings(side, r, n),
            Place::Compare { .. } => self.draw_compare(side, r),
            Place::Space(p) => self.draw_space(side, r, &p),
            _ => {
                self.scrolled(side, r, 1120.0, |app| app.draw_home());
            }
        }
    }

    /// Draws something that scrolls as a whole, no wider than `most`.
    pub fn scrolled(&mut self, side: u8, area: Rect, most: f32, draw: impl FnOnce(&mut App)) {
        let Some(p) = self.side_pane(side) else { return };
        p.area = area;
        let mut s: Scroll = p.scroll;
        // How high it is comes from the last time. Before that there is nothing to scroll.
        if s.content > 0.0 {
            s.step(&mut self.ui, s.content, area.h);
        }
        s.view = area.h;
        let pad = if area.w > 640.0 { 32.0 } else { 16.0 };
        let w = (area.w - pad * 2.0).clamp(80.0, most);
        let top = area.y - s.at;
        self.ui.c.push_clip(area);
        self.form.cards = true;
        self.form.at = Rect::new((area.x + (area.w - w) * 0.5).round(), top + 24.0, w, 0.0);
        draw(self);
        self.f_end();
        let used = self.form.at.y - top + 32.0;
        self.ui.c.pop_clip();
        if (used - s.content).abs() > 0.5 {
            s.content = used;
            self.ui.again = true;
        }
        s.bar(&mut self.ui, Wid::Bar(Bar::Pane(side)), area);
        // The controls beside it, such as a list of pages, don't scroll with it.
        if self.dialogs.is_empty() && self.reveal_stop {
            if let Some(f) = self.ui.focus_rect.filter(|f| f.x >= area.x && f.right() <= area.right()) {
                self.reveal_stop = false;
                s.reveal(f.y - top, f.h, 28.0);
            }
        }
        if let Some(p) = self.side_pane(side) {
            p.scroll = s;
        }
    }

    /// Equal tiles in as many columns as fit, at most `rows` of them. Returns how many there was
    /// room for.
    pub fn f_tiles(&mut self, n: usize, least: f32, h: f32, rows: usize, mut draw: impl FnMut(&mut App, usize, Rect)) -> usize {
        let at = self.form.at;
        let cols = (((at.w + GAP) / (least + GAP)) as usize).max(1);
        let w = (at.w - GAP * (cols - 1) as f32) / cols as f32;
        let n = n.min(cols.saturating_mul(rows));
        for i in 0..n {
            let r = Rect::new(at.x + (i % cols) as f32 * (w + GAP), at.y + (i / cols) as f32 * (h + GAP), w, h);
            // What is far out of view still has to be reachable with the keyboard.
            draw(self, i, r);
        }
        self.form.at.y += n.div_ceil(cols) as f32 * (h + GAP);
        n
    }

    /// The card behind something that can be clicked.
    pub fn tile(&mut self, id: Wid, r: Rect, tip: Option<&str>) {
        let ui = &mut self.ui;
        let radius = (ui.corner + 1.0).min(12.0);
        let (fill, edge) = (ui.t.raised, ui.t.border);
        ui.hit_with(id, r, Default::default(), tip);
        ui.c.round(r, radius, fill);
        ui.wash(id, r, radius);
        let g = ui.glow(id);
        let edge = edge.mix(ui.t.text3, g * 0.35);
        ui.c.stroke(r, radius, edge);
        ui.focus_ring(id, r, radius);
    }

    /// What can be done with a place that is shown on a page.
    pub fn place_items(&self, p: &Place) -> Vec<Item> {
        let (a, b, c) = (p.clone(), p.clone(), p.clone());
        let mut out = vec![
            Item::new("Open", glyph::OPEN, move |app| app.go(a.clone())),
            Item::new("Open in new tab", glyph::NEW_WINDOW, move |app| app.add_tab(vec![b.clone()], true)),
            Item::new("Open on the other side", glyph::SPLIT, move |app| app.toggle_split(Some(c.clone()))),
        ];
        let Place::Folder(f) = p else { return out };
        let (f1, f2, f3) = (f.clone(), f.clone(), f.clone());
        out.push(Item::new("Copy path", glyph::LINK, move |app| app.copy_said(&f1.to_string_lossy(), "the path")).line());
        out.push(Item::new("See what\u{2019}s taking up space", glyph::CHART, move |app| app.go(Place::Space(f2.clone()))));
        if self.is_pinned(f) {
            out.push(Item::new("Unpin from sidebar", glyph::UNPIN, move |app| app.set_pinned(&f3, false)));
        } else {
            out.push(Item::new("Pin to sidebar", glyph::PIN, move |app| app.set_pinned(&f3, true)));
        }
        out.extend(self.drive_items(p));
        out
    }
}

/// Draws a picture of a file in the middle of `r`, as large as fits. Returns where it went.
pub fn draw_art(ui: &mut Ui, art: &Art, shown: f32, r: Rect, video: bool, alpha: f32) -> Rect {
    let k = ui.c.scale;
    let (w, h) = art.img.fit(r.w * k, r.h * k);
    // On whole pixels, or a picture of the right size would be blurred for nothing.
    let b = r.center((w.round() / k).max(1.0), (h.round() / k).max(1.0));
    let alpha = alpha * shown;
    ui.moving |= shown < 1.0;
    let round = if art.solid { 5.0f32.min(b.w * 0.2).min(b.h * 0.2) } else { 0.0 };
    ui.c.image(&art.img, b, round, alpha);
    if art.solid {
        let edge = ui.t.text.a(0.14 * alpha);
        ui.c.stroke(b, round, edge);
        if video && b.w > 40.0 {
            let d = (b.w.min(b.h) * 0.22).clamp(16.0, 30.0);
            let play = Rect::new(b.x + 6.0, b.bottom() - d - 6.0, d, d);
            ui.c.round(play, d * 0.5, Color::BLACK.a(0.62 * alpha));
            ui.c.icon(glyph::PLAY, play, d * 0.5, Color::WHITE.a(alpha));
        }
    }
    b
}

/// Which side of a split view something was drawn on.
pub fn side_of(panes: &[Pane], x: f32, y: f32) -> Option<u8> {
    panes.iter().position(|p| p.area.contains(x, y)).map(|i| i as u8)
}
