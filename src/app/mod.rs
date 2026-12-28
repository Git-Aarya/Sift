//! The app itself: what is open, what is going on, and how all of it is drawn. Knows nothing
//! about window messages, so the same code runs in a window and in tests without one.

pub mod arrange;
pub mod chrome;
pub mod files;
pub mod flow;
pub mod input;
pub mod load;
pub mod menu;
pub mod ops;
pub mod pane;
pub mod place;
pub mod run;
pub mod side;
pub mod work;
pub mod world;

use std::path::PathBuf;

use gfx::{Canvas, FxSet, Rect};

use crate::cmd::Keymap;
use crate::config::Config;
use crate::sys::{fmt, kind, reg};
use crate::ui::icons::Icons;
use crate::ui::{Field, Theme, Ui, Wid};
use menu::Menu;
use pane::Pane;
use place::{Names, Place};
use side::Side;
use work::Work;
use world::World;

/// One or two panes next to each other.
pub struct Tab {
    pub panes: Vec<Pane>,
    pub active: usize,
    /// How much of the width the first pane gets.
    pub share: f32,
}

impl Tab {
    pub fn pane(&self) -> &Pane {
        &self.panes[self.active]
    }
    pub fn pane_mut(&mut self) -> &mut Pane {
        &mut self.panes[self.active]
    }
}

/// Which part of the window the keyboard goes to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Focus {
    #[default]
    Files,
    Filter,
    Path,
    Rename,
}

/// The address bar while it is being typed in.
#[derive(Default)]
pub struct PathEdit {
    pub field: Field,
    /// Matching folders below the text, and the highlighted one.
    pub hints: Vec<PathBuf>,
    pub at: Option<usize>,
}

pub struct Rename {
    pub pane: u32,
    /// Row number in the pane's listing.
    pub row: usize,
    pub field: Field,
    pub problem: Option<&'static str>,
}

/// What the mouse is dragging.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Grab {
    #[default]
    None,
    /// Pressed on something; may turn into a drag.
    Rows { side: u8, pos: usize, at: (f32, f32), was_picked: bool },
    Marquee { side: u8, from: (f32, f32), keep: Vec<usize> },
    Bar { bar: crate::ui::wid::Bar, grab: f32 },
    SideEdge,
    PreviewEdge,
    PaneEdge,
    Column { side: u8, col: u8, from: f32, width: f32 },
    Tab { from: usize, at: f32, moved: bool },
    Pin { from: usize, at: f32, moved: bool },
    Text(Wid),
    Zoom,
}

/// Something only the window can do.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Minimize,
    Maximize,
    Close,
    FullScreen,
    /// Starts dragging files out of the window.
    Drag(Vec<PathBuf>),
    NewWindow(Vec<String>),
}

pub struct App {
    pub ui: Ui,
    pub icons: Icons,
    pub cfg: Config,
    /// When to write the settings file, a moment after the last change.
    pub save_at: Option<f64>,
    pub keys: Keymap,
    pub world: World,
    pub work: Work,
    pub helpers: crate::helper::Helpers,
    /// When to see again whether a helper can go.
    rest_at: Option<f64>,
    pub tabs: Vec<Tab>,
    pub tab: usize,
    pub closed: Vec<Vec<String>>,
    pub side: Side,
    pub grab: Grab,
    pub focus: Focus,
    pub menu: Option<Menu>,
    pub path: PathEdit,
    pub rename: Option<Rename>,
    /// Paths that were cut, drawn faded until they are pasted.
    pub cut: FxSet<PathBuf>,
    pub acts: Vec<Act>,
    pub system_dark: bool,
    pub maximized: bool,
    pub full: bool,
    /// Wait this long for folders to load before drawing, so quick ones never flash empty.
    pub hold: Option<std::time::Instant>,
    /// Without a window, for tests and pictures. Leaves the clipboard and the desktop alone.
    pub headless: bool,
    /// When the selection last changed with the mouse, for the bar that appears with it.
    pub picked_at: f64,
    /// Letters typed in quick succession, and when.
    pub jump: (String, f64),
    next_id: u32,
}

pub fn parse_query(text: &str) -> index::Query {
    index::Query::parse(text, fmt::now() as u64, kind::numbers, |ext| kind::of(ext) as u8)
}

impl App {
    pub fn new(cfg: Config, wake: impl Fn() + Send + Sync + 'static, headless: bool) -> Self {
        let system_dark = reg::apps_use_dark();
        let ui = Ui::new(Canvas::new(gfx::Fonts::new().expect("DirectWrite is part of Windows")), Theme::new(cfg.palette(system_dark)));
        let mut app = Self {
            ui,
            icons: Icons::default(),
            keys: Keymap::new(&cfg.keys),
            cfg,
            save_at: None,
            world: World::quick(),
            work: Work::new(wake),
            helpers: Default::default(),
            rest_at: None,
            tabs: Vec::new(),
            tab: 0,
            closed: Vec::new(),
            side: Side::default(),
            grab: Grab::None,
            focus: Focus::Files,
            menu: None,
            path: PathEdit::default(),
            rename: None,
            cut: FxSet::default(),
            acts: Vec::new(),
            system_dark,
            maximized: false,
            full: false,
            hold: None,
            headless,
            picked_at: 0.0,
            jump: (String::new(), 0.0),
            next_id: 1,
        };
        app.restyle();
        app.look_around();
        app
    }

    pub fn id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    /// Finds drives and cloud folders again, without holding anything up.
    pub fn look_around(&mut self) {
        self.work.run(World::look, |app, w| {
            if app.world != w {
                app.world = w;
                app.side.stale = true;
            }
        });
    }

    /// Applies settings that change how things look.
    pub fn restyle(&mut self) {
        self.ui.t = Theme::new(self.cfg.palette(self.system_dark));
        self.ui.corner = self.cfg.corner;
        self.ui.animate = self.cfg.animations;
        self.ui.c.fonts.set_family(gfx::Family::Ui, &self.cfg.font);
        self.icons.clear();
        self.side.stale = true;
    }

    /// Settings changed: save them soon, and bring everything that depends on them up to date.
    pub fn changed(&mut self) {
        self.save_at = Some(self.ui.now + 0.8);
        self.side.stale = true;
    }

    pub fn names(&self) -> Names<'_> {
        Names { cfg: &self.cfg, world: &self.world }
    }

    pub fn here(&self) -> &Pane {
        self.tabs[self.tab].pane()
    }
    pub fn here_mut(&mut self) -> &mut Pane {
        self.tabs[self.tab].pane_mut()
    }
    pub fn pane_by_id(&mut self, id: u32) -> Option<&mut Pane> {
        self.tabs.iter_mut().flat_map(|t| &mut t.panes).find(|p| p.id == id)
    }
    /// The pane on one side of the open tab.
    pub fn side_pane(&mut self, side: u8) -> Option<&mut Pane> {
        self.tabs[self.tab].panes.get_mut(side as usize)
    }

    pub fn add_tab(&mut self, places: Vec<Place>, show: bool) {
        let ids: Vec<u32> = places.iter().take(2).map(|_| self.id()).collect();
        let panes = places.into_iter().zip(&ids).map(|(p, &id)| Pane::new(id, p, &self.cfg)).collect();
        let at = if self.tabs.is_empty() { 0 } else { self.tab + 1 };
        self.tabs.insert(at, Tab { panes, active: 0, share: 0.5 });
        if show {
            self.show_tab(at);
        }
        for id in ids {
            self.reload(id);
        }
    }

    pub fn show_tab(&mut self, i: usize) {
        self.tab = i.min(self.tabs.len() - 1);
        self.focus = Focus::Files;
        self.rename = None;
    }

    pub fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let t = self.tabs.remove(i);
        self.closed.push(t.panes.iter().map(|p| p.place.to_text()).collect());
        if self.closed.len() > 20 {
            self.closed.remove(0);
        }
        if self.tabs.is_empty() {
            self.acts.push(Act::Close);
            self.add_tab(vec![Place::Home], true);
            return;
        }
        if self.tab > i || self.tab >= self.tabs.len() {
            self.tab -= 1;
        }
        self.show_tab(self.tab);
    }

    /// Everything that has to happen before a frame, and whatever is due by the clock.
    pub fn tick(&mut self, now: f64) {
        while let Some(f) = self.work.next() {
            f(self);
        }
        if let Some(until) = self.hold.take() {
            while self.tabs[self.tab].panes.iter().any(|p| matches!(p.state, pane::State::Loading)) {
                let left = until.saturating_duration_since(std::time::Instant::now());
                match (!left.is_zero()).then(|| self.work.wait(left)).flatten() {
                    Some(f) => f(self),
                    None => break,
                }
            }
        }
        let due: Vec<u32> = self.tabs.iter().flat_map(|t| &t.panes).filter(|p| p.stale.is_some_and(|s| s <= now)).map(|p| p.id).collect();
        for id in due {
            self.reload(id);
        }
        if self.save_at.is_some_and(|s| s <= now) {
            self.save();
        }
        self.rest_at = self.rest_helpers(now);
    }

    pub fn save(&mut self) {
        self.save_at = None;
        self.remember_tabs();
        let _ = self.cfg.save(&Config::file());
    }

    pub fn remember_tabs(&mut self) {
        self.cfg.tabs = self.tabs.iter().map(|t| t.panes.iter().map(|p| p.place.to_text()).collect()).collect();
        self.cfg.active_tab = self.tab;
    }

    /// When something is due next, on the app's own clock.
    pub fn next_due(&self) -> Option<f64> {
        let panes = self.tabs.iter().flat_map(|t| &t.panes).filter_map(|p| p.stale);
        panes.chain(self.ui.wake).chain(self.save_at).chain(self.rest_at).min_by(f64::total_cmp)
    }

    /// Describes one frame. `scale` is the monitor's.
    pub fn frame(&mut self, w: i32, h: i32, scale: f32, now: f64) {
        self.ui.now = self.ui.now.min(now);
        self.tick(now);
        // Hovering can change what is drawn, so go around again when it did.
        for _ in 0..3 {
            self.ui.begin(w, h, scale * self.cfg.zoom, now);
            self.draw();
            if !self.ui.end() {
                break;
            }
        }
    }

    fn draw(&mut self) {
        let (w, h) = self.ui.c.size();
        let mut all = Rect::new(0.0, 0.0, w, h);
        let back = self.ui.t.back;
        self.ui.c.fill(all, back);
        let want = if self.cfg.sidebar && w > 560.0 { self.cfg.sidebar_width } else { 0.0 };
        let sw = self.ui.ease(1, want, want, 0.045);
        if sw > 0.5 {
            let r = all.cut_left(sw);
            self.ui.c.push_clip(r);
            // Slides out as a whole and doesn't squeeze its text on the way.
            self.draw_side(Rect::new(r.right() - self.cfg.sidebar_width, 0.0, self.cfg.sidebar_width, h));
            self.ui.c.pop_clip();
        }
        let top = all.cut_top(44.0);
        self.draw_top(top, sw < 1.0);
        let nav = all.cut_top(44.0);
        self.draw_nav(nav);
        if self.cfg.status {
            let status = all.cut_bottom(30.0);
            self.draw_status(status);
        } else {
            all.cut_bottom(8.0);
        }
        all.cut_right(8.0);
        if sw < 8.0 {
            all.cut_left(8.0 - sw);
        }
        self.draw_panes(all);
        self.draw_path_hints();
        self.draw_menu();
    }
}

/// What the window tells the app about itself.
impl App {
    pub fn focus_changed(&mut self, on: bool) {
        self.ui.window_active = on;
        if !on {
            self.menu = None;
            self.drop_grab();
        }
    }

    /// Ends a drag without finishing it.
    pub fn drop_grab(&mut self) {
        self.grab = Grab::None;
        self.ui.down = Wid::None;
    }

    /// Frees caches that the next frame can fill again.
    pub fn trim(&mut self) {
        self.ui.c.trim();
        self.icons.clear();
    }
}
