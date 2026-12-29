//! The app itself: what is open, what is going on, and how all of it is drawn. Knows nothing
//! about window messages, so the same code runs in a window and in tests without one.

pub mod accounts;
pub mod arrange;
pub mod chrome;
pub mod columns;
pub mod copies;
pub mod desktop;
pub mod dialog;
pub mod doc;
pub mod dragging;
pub mod files;
pub mod flow;
pub mod form;
pub mod home;
pub mod input;
pub mod jobs;
pub mod keys;
pub mod letters;
pub mod load;
pub mod look;
pub mod looks;
pub mod menu;
pub mod network;
pub mod notes;
pub mod openers;
pub mod ops;
pub mod palette;
pub mod page;
pub mod pages;
pub mod pane;
pub mod place;
pub mod remote;
mod repo;
pub mod run;
pub mod keeper;
#[cfg(test)]
pub mod random;
#[cfg(test)]
pub mod stage;
pub mod renaming;
pub mod tidying;
mod scripts;
pub mod search;
pub mod settings;
mod sieve;
mod sharing;
pub mod shelf;
pub mod side;
pub mod source;
pub mod compare;
pub mod space;
pub mod table;
pub mod thumbs;
pub mod tools;
pub mod undo;
pub mod viewer;
pub mod voice;
pub mod work;
pub mod world;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use connect::{Caps, Item, Provider};
use gfx::{Canvas, FxMap, FxSet, Rect};

use crate::cmd::Keymap;
use crate::config::{Config, Pin};
use crate::store::{self, Saved, Store};
use crate::sys::data::Data;
use crate::sys::drives::Known;
use crate::sys::{fmt, kind, reg};
use crate::ui::icons::Icons;
use crate::ui::{Field, Theme, Ui, Wid};
use dialog::Dialog;
use dragging::Over;
use form::Form;
use jobs::{Job, Toast};
use menu::Menu;
use pane::Pane;
use place::{Names, Place};
use remote::{Catalog, Inner};
use side::Side;
use undo::Past;
use work::Work;
use world::World;

/// One or two panes next to each other.
pub struct Tab {
    pub panes: Vec<Pane>,
    /// The folders shown beside those, for the panes that show folders in columns.
    pub strips: Vec<Pane>,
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
    /// All lists in it, with the columns beside them.
    pub fn lists(&self) -> impl Iterator<Item = &Pane> {
        self.panes.iter().chain(&self.strips)
    }
    pub fn lists_mut(&mut self) -> impl Iterator<Item = &mut Pane> {
        self.panes.iter_mut().chain(&mut self.strips)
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
    /// The rows of the sidebar.
    Side,
    /// The controls of a dialog or page.
    Form,
    /// The box that finds everything.
    Palette,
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
    /// Pressed on something; may turn into a drag. The second button asks what to do at the end.
    Rows { side: u8, pos: usize, at: (f32, f32), was_picked: bool, right: bool },
    /// Things out of an archive or account, which are in `App::carried`.
    Carry,
    Marquee { side: u8, from: (f32, f32), keep: Vec<usize> },
    /// A file on the shelf, or all of it.
    Shelf { n: u16, at: (f32, f32) },
    Bar { bar: crate::ui::wid::Bar, grab: f32 },
    SideEdge,
    PreviewEdge,
    PaneEdge,
    Column { side: u8, col: u8, from: f32, width: f32 },
    /// The name of a column, to put it somewhere else.
    Head { side: u8, id: crate::config::Column, at: f32, moved: bool },
    Tab { from: usize, at: f32, moved: bool },
    /// The edge of a column in the columns view.
    StripEdge { side: u8, n: u8 },
    Pin { section: &'static str, from: usize, at: f32, moved: bool },
    Text(Wid),
    Slide(u16),
    /// A row of a list that is put in order.
    Order { list: u16, row: usize, at: f32, moved: bool },
    /// Marks text in what is looked at, or moves a picture. From where, and where the picture was.
    Look { at: (f32, f32), pan: (f32, f32) },
    Zoom,
}

/// Something only the window can do.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Minimize,
    Maximize,
    Close,
    FullScreen,
    /// Starts dragging files, with the second mouse button or the first.
    Drag(Vec<PathBuf>, bool),
    /// Drags what is in `App::carried`, by the names the files will have.
    Carry(Vec<PathBuf>),
    NewWindow(Vec<String>),
    /// Shows the menu Windows has for these, at a point in the window.
    WindowsMenu { paths: Vec<PathBuf>, at: (f32, f32) },
    /// Leaves the screen while something is still being finished, and comes back.
    Hide,
    Show,
    /// Ends every window, and what waits in the background.
    Quit,
    /// The settings were written, which other windows should know.
    Saved,
}

pub struct App {
    pub ui: Ui,
    pub icons: Icons,
    pub thumbs: thumbs::Thumbs,
    pub cfg: Config,
    /// When to write the settings file, a moment after the last change.
    pub save_at: Option<f64>,
    store: Arc<Mutex<Store>>,
    /// How often settings were saved.
    saves: u64,
    /// The last save whose outcome is known here.
    heard: u64,
    /// The last try failed, which has been said.
    save_failed: bool,
    /// The settings file that is being read to take over what is in it.
    pending_import: Option<u32>,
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
    pub strip: chrome::TabStrip,
    /// What is being dragged out of an archive or account.
    pub carried: Option<Inner>,
    /// Where those go when another program takes them.
    pub outside: Option<dragging::Outside>,
    /// What is being dragged over the window, from here or from another program.
    pub over: Option<Over>,
    /// Files of this window are being dragged.
    pub giving: bool,
    pub focus: Focus,
    pub menu: Option<Menu>,
    pub palette: Option<Box<palette::Palette>>,
    /// What the search can start.
    programs: palette::Programs,
    /// What Windows opens files with, for choosing something else.
    pub openers: openers::Openers,
    /// The controls of whatever is on top: a page, or the dialog above it.
    pub form: Form,
    /// The page's controls while a dialog is above them, and what a dialog said when it closed.
    pub page_form: Form,
    form_said: Form,
    pub dialogs: Vec<Dialog>,
    sharing: Option<sharing::Sharing>,
    repos: repo::Cache,
    /// Dialogs that wait for the open one to be closed.
    queued: Vec<Dialog>,
    /// The focused control should be scrolled into view.
    reveal_stop: bool,
    /// A theme was just made, so its colours should come into view.
    new_theme: bool,
    /// A shortcut that is being changed. Takes every key while its dialog is open.
    recording: Option<keys::Recorder>,
    /// Someone is signing in to an account in their browser.
    signing: Option<accounts::SignIn>,
    pub jobs: Vec<Job>,
    pub toasts: Vec<Toast>,
    /// Close the window as soon as the last job has ended.
    pub close_when_done: bool,
    pub desktop: desktop::Desktop,
    /// The settings were deleted along with the program, so nothing writes them again.
    pub gone: bool,
    /// Someone chose to close it no matter what.
    leaving: bool,
    pub path: PathEdit,
    pub rename: Option<Rename>,
    /// Names that lists show already, although their files are only just getting them.
    pub names_to_come: Vec<PathBuf>,
    /// Paths that were cut, drawn faded until they are pasted.
    pub cut: FxSet<PathBuf>,
    /// The clipboard when there is no window.
    fake_clip: Data,
    /// Things copied in an archive or account, and whether they go away there when they are pasted.
    inner_clip: Option<(Inner, bool)>,
    /// Windows' count of changes to the clipboard after our last one.
    clip_seen: u32,
    pub undo: Vec<Past>,
    pub redo: Vec<Past>,
    /// Exists for as long as one of them is being undone.
    stepping: std::sync::Weak<()>,
    /// What to undo or do again after that.
    steps: std::collections::VecDeque<undo::Step>,
    pub notes: notes::Notes,
    pub shelf: shelf::Shelf,
    /// The dialog for many new names, while it is open.
    pub renaming: Option<Box<renaming::Batch>>,
    /// The same for tidying up, and what does that by itself.
    tidying: Option<Box<tidying::Tidying>>,
    pub keeper: keeper::Keeper,
    /// Open connections to accounts, and what their folders looked like.
    clouds: FxMap<String, Arc<dyn Provider>>,
    seen: Vec<(String, Vec<Item>, Caps)>,
    /// Archives that are open, and the passwords of those that have one.
    archives: Vec<Catalog>,
    passwords: FxMap<PathBuf, String>,
    /// What to do after a download, and files that were opened from inside something.
    after: FxMap<u32, remote::Then>,
    opened: FxMap<String, Vec<PathBuf>>,
    /// Copies that somebody worked on and was told about, and whether there was a word about ones
    /// from earlier.
    told_copies: FxSet<PathBuf>,
    told_kept: bool,
    pub index: search::Indexer,
    pub home: home::Home,
    /// What the preview shows.
    pub look: look::Look,
    /// Buttons of the toolbar that the window is too narrow for.
    overflow: Vec<crate::cmd::Cmd>,
    /// What this PC can convert with, once somebody asked.
    tools: Option<Arc<convert::Tools>>,
    /// Kinds of new files that other programs offer: what they are called, and their ending.
    new_kinds: Option<Vec<(String, String)>>,
    pub acts: Vec<Act>,
    pub system_dark: bool,
    pub maximized: bool,
    pub full: bool,
    /// Wait this long for folders to load before drawing, so quick ones never flash empty.
    pub hold: Option<std::time::Instant>,
    /// Without a window, for tests and pictures. Leaves the clipboard and the desktop alone.
    pub headless: bool,
    /// What Windows would have been asked to do, for those tests.
    pub asked: Vec<String>,
    /// When the selection last changed with the mouse, for the bar that appears with it.
    pub picked_at: f64,
    /// Where that bar is in this frame.
    pub bar: Option<gfx::Rect>,
    /// The buttons above search results in this frame, from left to right.
    pub pills: Vec<sieve::Pill>,
    /// Letters typed in quick succession, and when.
    pub jump: (String, f64),
    /// The filter has the keyboard, but the files were touched after it.
    pub on_rows: bool,
    /// Shown on everything that can be pressed, after tapping Alt.
    letters: Option<letters::Letters>,
    next_id: u32,
}

pub fn parse_query(text: &str) -> index::Query {
    index::Query::parse(text, fmt::now() as u64, kind::numbers, |ext| kind::of(ext) as u8)
}

/// The settings file. A thread that stumbled while it had it leaves it usable.
fn lock(s: &Mutex<Store>) -> MutexGuard<'_, Store> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

impl App {
    pub fn new(cfg: Config, wake: impl Fn() + Send + Sync + 'static, headless: bool) -> Self {
        let system_dark = reg::apps_use_dark();
        let ui = Ui::new(Canvas::new(gfx::Fonts::new().expect("DirectWrite is part of Windows")), Theme::new(cfg.palette(system_dark)));
        let mut index = search::Indexer::default();
        // The window comes first. Anything that can wait does.
        index.next = (!headless).then_some(5.0);
        let mut app = Self {
            ui,
            icons: Icons::default(),
            thumbs: Default::default(),
            keys: Keymap::new(&cfg.keys),
            store: Arc::new(Mutex::new(Store::new(Config::file(), &cfg))),
            cfg,
            save_at: None,
            saves: 0,
            heard: 0,
            save_failed: false,
            pending_import: None,
            world: World::quick(),
            work: Work::new(wake),
            helpers: Default::default(),
            rest_at: None,
            tabs: Vec::new(),
            tab: 0,
            closed: Vec::new(),
            side: Side::default(),
            grab: Grab::None,
            strip: Default::default(),
            carried: None,
            outside: None,
            over: None,
            giving: false,
            focus: Focus::Files,
            menu: None,
            palette: None,
            programs: Default::default(),
            openers: Default::default(),
            form: Form::default(),
            page_form: Form::default(),
            form_said: Form::default(),
            dialogs: Vec::new(),
            sharing: None,
            repos: Default::default(),
            queued: Vec::new(),
            reveal_stop: false,
            new_theme: false,
            recording: None,
            signing: None,
            jobs: Vec::new(),
            toasts: Vec::new(),
            close_when_done: false,
            desktop: Default::default(),
            gone: false,
            leaving: false,
            path: PathEdit::default(),
            rename: None,
            names_to_come: Vec::new(),
            cut: FxSet::default(),
            fake_clip: Data::Nothing,
            inner_clip: None,
            clip_seen: 0,
            undo: Vec::new(),
            notes: Default::default(),
            shelf: Default::default(),
            renaming: None,
            tidying: None,
            keeper: Default::default(),
            redo: Vec::new(),
            stepping: Default::default(),
            steps: Default::default(),
            clouds: FxMap::default(),
            seen: Vec::new(),
            archives: Vec::new(),
            passwords: FxMap::default(),
            after: FxMap::default(),
            opened: FxMap::default(),
            told_copies: FxSet::default(),
            told_kept: false,
            index,
            home: Default::default(),
            look: Default::default(),
            overflow: Vec::new(),
            tools: None,
            new_kinds: None,
            acts: Vec::new(),
            system_dark,
            maximized: false,
            full: false,
            hold: None,
            headless,
            asked: Vec::new(),
            picked_at: 0.0,
            bar: None,
            pills: Vec::new(),
            jump: (String::new(), 0.0),
            on_rows: false,
            letters: None,
            next_id: 1,
        };
        app.first_pins();
        app.restyle();
        app.look_around();
        app.look_at_shelf();
        if !headless {
            app.keeper.again(2.4);
        }
        app
    }

    /// The folders everybody uses are pinned from the start.
    fn first_pins(&mut self) {
        if std::mem::replace(&mut self.cfg.pins_ready, true) {
            return;
        }
        for k in [Known::Desktop, Known::Downloads, Known::Documents, Known::Pictures] {
            if let Some(p) = self.world.known(k).map(|p| p.to_path_buf()).filter(|p| !self.is_pinned(p)) {
                self.cfg.pins.push(Pin { path: p, name: String::new() });
            }
        }
    }

    /// Where windows and tabs start.
    pub fn start_place(&self) -> Place {
        Place::parse(&self.cfg.start).unwrap_or(Place::Home)
    }

    pub fn id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    /// Finds drives and cloud folders again, without holding anything up.
    pub fn look_around(&mut self) {
        self.work.run(World::look, |app, w| {
            if app.world != w {
                let before = std::mem::replace(&mut app.world, w);
                app.side.stale = true;
                app.phones_changed(&before.phones);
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
        self.tabs.iter_mut().flat_map(Tab::lists_mut).find(|p| p.id == id)
    }
    /// Where the tab is now that has a pane.
    pub fn tab_of(&self, pane: u32) -> Option<usize> {
        self.tabs.iter().position(|t| t.panes.iter().any(|p| p.id == pane))
    }
    /// The same together with the settings.
    fn pane_and_cfg(&mut self, id: u32) -> Option<(&mut Pane, &Config)> {
        let cfg = &self.cfg;
        self.tabs.iter_mut().flat_map(Tab::lists_mut).find(|p| p.id == id).map(|p| (p, cfg))
    }
    /// The pane on one side of the open tab.
    pub fn side_pane(&mut self, side: u8) -> Option<&mut Pane> {
        self.tabs[self.tab].panes.get_mut(side as usize)
    }

    pub fn add_tab(&mut self, places: Vec<Place>, show: bool) {
        let ids: Vec<u32> = places.iter().take(2).map(|_| self.id()).collect();
        let panes = places.into_iter().zip(&ids).map(|(p, &id)| Pane::new(id, p, &self.cfg)).collect();
        let at = if self.tabs.is_empty() { 0 } else { self.tab + 1 };
        self.tabs.insert(at, Tab { panes, strips: Vec::new(), active: 0, share: 0.5 });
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
        self.put_away(t);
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

    /// Remembers a tab that is going away, and ends what it was still waiting for.
    fn put_away(&mut self, t: Tab) {
        self.closed.push(t.panes.iter().map(|p| p.place.to_text()).collect());
        if self.closed.len() > 20 {
            self.closed.remove(0);
        }
        self.let_go(t.panes);
        self.let_go(t.strips);
    }

    /// Takes in what was finished in the background. However much there is, the window gets drawn in
    /// between.
    fn take_in(&mut self) {
        let began = std::time::Instant::now();
        while let Some(f) = self.work.next() {
            f(self);
            if began.elapsed().as_millis() > 60 {
                return self.work.tx.wake();
            }
        }
    }

    /// Everything that has to happen before a frame, and whatever is due by the clock.
    pub fn tick(&mut self, now: f64) {
        self.take_in();
        self.next_step();
        if let Some(until) = self.hold.take() {
            while self.tabs[self.tab].lists().any(|p| matches!(p.state, pane::State::Loading)) {
                let left = until.saturating_duration_since(std::time::Instant::now());
                match (!left.is_zero()).then(|| self.work.wait(left)).flatten() {
                    Some(f) => f(self),
                    None => break,
                }
            }
        }
        let due: Vec<u32> = self.tabs.iter().flat_map(Tab::lists).filter(|p| p.stale.is_some_and(|s| s <= now)).map(|p| p.id).collect();
        for id in due {
            self.reload(id);
        }
        if self.save_at.is_some_and(|s| s <= now) {
            self.save();
            self.tell_taskbar();
        }
        if self.keeper.next.is_some_and(|t| t <= now) {
            self.keep_tidy();
        }
        if self.index.next.is_some_and(|t| t <= now) {
            self.index.next = None;
            self.update_index();
            self.tidy_copies();
        }
        self.drag_tick();
        self.drop_columns();
        self.look_tick(now);
        if self.close_when_done && self.jobs.is_empty() && self.dialogs.is_empty() {
            self.close_when_done = false;
            self.acts.push(Act::Close);
        }
        let index = self.index.open.rest().map(|left| now + left);
        self.rest_at = self.rest_helpers(now).into_iter().chain(index).min_by(f64::total_cmp);
    }

    /// Whether the window may close right away. Otherwise asks what should become of the work that
    /// isn't done.
    pub fn may_close(&mut self) -> bool {
        if self.jobs.is_empty() || self.leaving {
            return true;
        }
        let list: Vec<String> = self.jobs.iter().take(4).map(|j| j.title.clone()).collect();
        let d = Dialog::new("Something isn\u{2019}t finished yet", crate::ui::glyph::WARNING, move |app| {
            for t in &list {
                app.f_note(t);
                app.f_gap(4.0);
            }
        })
        .ok("Stop and close", |app| {
            app.leaving = true;
            app.jobs.iter().map(|j| j.id).collect::<Vec<_>>().into_iter().for_each(|id| app.stop_job(id));
            app.acts.push(Act::Close);
        })
        .danger()
        .cancel_says("Keep it open")
        .other("Finish in the background", |app| {
            app.close_when_done = true;
            app.acts.push(Act::Hide);
        });
        self.open_dialog(d);
        false
    }

    /// The number of the next save, if there is anything to write to.
    fn next_save(&mut self) -> Option<u64> {
        self.save_at = None;
        // Without a window, the settings are only a stand-in.
        if self.gone || self.headless && std::env::var_os("SIFT_HOME").is_none() {
            return None;
        }
        // Before there is a window, there are no tabs either.
        if !self.tabs.is_empty() {
            self.remember_tabs();
        }
        self.saves += 1;
        Some(self.saves)
    }

    /// Writes down what was changed. Disks can take their time, so nobody waits for it.
    pub fn save(&mut self) {
        let Some(n) = self.next_save() else { return };
        let (store, cfg, heard) = (self.store.clone(), self.cfg.clone(), self.heard);
        self.work.run(move || {
            let done = lock(&store).save(&cfg, n, heard);
            (done, cfg)
        }, move |app, (done, sent)| app.saved(n, done, Some(sent)));
    }

    /// The same when there is no later, because the window is about to go.
    pub fn save_now(&mut self) {
        if let Some(n) = self.next_save() {
            let done = lock(&self.store).save(&self.cfg, n, self.heard);
            self.saved(n, done, None);
        }
    }

    /// Settings were written, or not. More may have been changed since they were `sent`.
    fn saved(&mut self, n: u64, done: std::io::Result<Saved>, sent: Option<Config>) {
        match done {
            Ok(s) => {
                self.save_failed = false;
                if s.wrote {
                    self.acts.push(Act::Saved);
                }
                self.hear(n, s.news, sent);
            }
            Err(e) => {
                self.heard = self.heard.max(n);
                // It may work again in a moment. Until then, saying it once is enough.
                self.save_at = self.save_at.or(Some(self.ui.now + 10.0));
                if !std::mem::replace(&mut self.save_failed, true) {
                    self.warn(format!("Your settings can\u{2019}t be saved at the moment. {}", fileops::Error::from(e)));
                }
            }
        }
    }

    /// Settings came back that other windows changed. More may have been changed here since they were
    /// `sent`.
    fn hear(&mut self, n: u64, news: Option<crate::config::Config>, sent: Option<Config>) {
        self.heard = self.heard.max(n);
        if let Some(new) = news {
            self.take_settings(match sent {
                Some(sent) if sent != self.cfg => store::rebase(&sent, &self.cfg, &new),
                _ => new,
            });
        }
    }

    /// Another window changed the settings.
    pub fn read_settings(&mut self) {
        if self.gone {
            return;
        }
        self.saves += 1;
        let (store, cfg, heard, n) = (self.store.clone(), self.cfg.clone(), self.heard, self.saves);
        self.work.run(move || (lock(&store).again(&cfg, n, heard), cfg), move |app, (news, sent)| app.hear(n, news, Some(sent)));
    }

    /// Says where the settings come from, and what their owner should know about that.
    pub fn use_store(&mut self, store: Store, problem: Option<String>) {
        let file = store.path().to_path_buf();
        *lock(&self.store) = store;
        match problem {
            Some(p) => self.warn(p),
            None => self.work.maybe(move || { store::back_up(&file); None::<()> }, |_, _| {}),
        }
    }

    /// Something went wrong in Sift itself, which isn't anybody else's fault.
    pub fn tell_mistake(&mut self) {
        const TEXT: &str = "Something went wrong in Sift";
        if !self.toasts.iter().any(|t| t.text() == TEXT) {
            self.toast_with(crate::ui::glyph::WARNING, TEXT, "Details", |app| app.reveal(&crate::sys::errors::file()));
        }
    }

    /// Gets back on its feet after a mistake of its own. What may have caused it is closed, and more
    /// of it when it happens again right away.
    pub fn get_up(&mut self, times: u32) {
        self.drop_grab();
        (self.menu, self.letters) = (None, None);
        if times >= 2 {
            self.close_palette();
            self.dialogs.clear();
            self.queued.clear();
            (self.renaming, self.tidying, self.rename) = (None, None, None);
            self.look = Default::default();
            self.focus = Focus::Files;
        }
        if times >= 3 {
            self.go(Place::Home);
        }
        self.tell_mistake();
        if self.save_at.is_some() {
            self.save();
        }
    }

    /// Catches up with what happened while no window was open.
    pub fn wake(&mut self, now: f64) {
        self.ui.now = now;
        let (store, cfg, problem) = Store::open(Config::file());
        self.cfg = cfg;
        self.use_store(store, problem);
        self.system_dark = reg::apps_use_dark();
        self.keys = Keymap::new(&self.cfg.keys);
        self.first_pins();
        self.restyle();
        self.look_around();
        self.look_at_shelf();
        self.keeper.again(now);
        self.index.next = Some(now + 5.0);
    }

    /// The name of the window, as the taskbar shows it.
    pub fn title(&self) -> String {
        format!("{} \u{2013} Sift", self.names().title(&self.here().place))
    }

    pub fn remember_tabs(&mut self) {
        self.cfg.tabs = self.tabs.iter().map(|t| t.panes.iter().map(|p| p.place.to_text()).collect()).collect();
        self.cfg.active_tab = self.tab;
    }

    /// When something is due next, on the app's own clock.
    pub fn next_due(&self) -> Option<f64> {
        let panes = self.tabs.iter().flat_map(Tab::lists).filter_map(|p| p.stale);
        let looks = self.look.next_due().into_iter().chain(self.thumbs.again);
        panes.chain(self.ui.wake).chain(self.save_at).chain(self.rest_at).chain(self.index.next).chain(self.keeper.next).chain(looks).min_by(f64::total_cmp)
    }

    /// Goes on with what is due while the window can't be seen.
    pub fn unseen(&mut self, now: f64) {
        self.ui.now = now;
        // Nothing moves on a screen that isn't there. Drawing again starts these anew.
        (self.ui.moving, self.ui.wake, self.thumbs.again) = (false, None, None);
        self.tick(now);
    }

    /// The same before there is a window at all. Returns when to come back.
    pub fn wait_unseen(&mut self, now: f64) -> Option<f64> {
        self.ui.now = now;
        self.take_in();
        if self.save_at.is_some_and(|s| s <= now) {
            self.save();
        }
        if self.keeper.next.is_some_and(|t| t <= now) {
            self.keep_tidy();
        }
        [self.save_at, self.keeper.next, self.rest_helpers(now)].into_iter().flatten().min_by(f64::total_cmp)
    }

    /// Describes one frame. `scale` is the monitor's.
    pub fn frame(&mut self, w: i32, h: i32, scale: f32, now: f64) {
        self.ui.now = self.ui.now.min(now);
        self.tick(now);
        // Hovering can change what is drawn, so go around again when it did.
        for _ in 0..3 {
            self.ui.begin(w, h, scale * self.cfg.zoom, now);
            self.thumbs.begin();
            self.draw();
            if !self.ui.end() {
                break;
            }
        }
        self.fetch_thumbs();
    }

    fn draw(&mut self) {
        self.notes.begin();
        let (w, h) = self.ui.c.size();
        let mut all = Rect::new(0.0, 0.0, w, h);
        let back = self.ui.t.back;
        self.ui.c.fill(all, back);
        let (right, side) = (self.cfg.sidebar_right, self.cfg.sidebar_width);
        let want = if self.cfg.sidebar && w > 560.0 { side } else { 0.0 };
        let sw = self.ui.ease(1, want, want, 0.045);
        // On the right it goes below the buttons of the window.
        let over = if right { all.cut_top(44.0) } else { Rect::default() };
        if sw > 0.5 {
            let r = if right { all.cut_right(sw) } else { all.cut_left(sw) };
            self.ui.c.push_clip(r);
            // Slides out as a whole and doesn't squeeze its text on the way.
            self.draw_side(Rect::new(if right { r.x } else { r.right() - side }, r.y, side, r.h));
            self.ui.c.pop_clip();
        } else {
            self.side.area = Rect::default();
        }
        let top = if right { over } else { all.cut_top(44.0) };
        self.draw_top(top, right || sw < 1.0);
        let nav = all.cut_top(44.0);
        self.draw_nav(nav);
        let status = all.cut_bottom(if self.cfg.status { 30.0 } else { 8.0 });
        all.cut_right(8.0);
        let left = if right { 0.0 } else { sw };
        if left < 8.0 {
            all.cut_left(8.0 - left);
        }
        let shelf = self.shelf_room(&mut all);
        let preview = self.preview_room(&mut all);
        // A page keeps its controls apart from those of a dialog above it, and has no focus then.
        let below = !self.dialogs.is_empty();
        let focus = self.ui.focus;
        if below {
            std::mem::swap(&mut self.form, &mut self.page_form);
            self.ui.focus = Wid::None;
        }
        self.form.clear();
        self.pills.clear();
        self.bar = None;
        self.draw_panes(all);
        if self.cfg.status { self.draw_status(status); }
        if below {
            std::mem::swap(&mut self.form, &mut self.page_form);
            self.ui.focus = focus;
        }
        if let Some((seen, card)) = preview {
            self.draw_preview(seen, card);
        }
        if let Some((seen, card)) = shelf {
            self.draw_shelf(seen, card);
        }
        self.draw_shelf_hint(all);
        self.draw_path_hints();
        self.draw_drop();
        self.draw_quick();
        self.draw_cards();
        self.draw_dialogs();
        self.draw_palette();
        self.draw_menu();
        self.draw_letters();
        self.ui.no_tips = self.over.is_some();
        self.notes.end();
    }
}

/// What the window tells the app about itself.
impl App {
    pub fn focus_changed(&mut self, on: bool) {
        self.git_focus(on);
        self.ui.window_active = on;
        if on {
            // Switches may have been thrown in Windows' own settings meanwhile.
            self.desktop.fresh = false;
            self.openers.ask_again();
            self.guard_keys();
            self.check_copies();
            self.look_at_shelf();
            self.check_comparisons();
            self.read_unwatched();
        } else {
            self.menu = None;
            self.letters = None;
            self.drop_grab();
        }
    }

    /// Ends a drag without finishing it.
    pub fn drop_grab(&mut self) {
        self.grab = Grab::None;
        self.ui.down = Wid::None;
        // Windows takes the mouse while things are carried to another program, which isn't the end.
        if !self.giving && self.carried.take().is_some() {
            self.over = None;
        }
    }

    /// Frees caches that the next frame can fill again.
    pub fn trim(&mut self) {
        self.ui.c.trim();
        self.icons.clear();
        self.thumbs.trim();
        self.seen.clear();
    }
}
