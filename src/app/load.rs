//! Opening places. Nothing here waits: a load runs on another thread and shows up when it is done.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use connect::{Cancel, Item};
use fileops::bin::Binned;
use gfx::FxMap;

use super::arrange::Section;
use super::pane::{Fix, Loaded, Spot, State};
use super::place::{Place, Step, PHONE};
use super::remote::Catalog;
use super::work::Tx;
use super::{App, Focus, Grab, Tab};
use crate::config::{Config, Mode, Opened};
use crate::helper::{Ask, Role, Tell};
use crate::sys::fmt::{self, Ticks};
use crate::sys::list::{self, Listing, Meta, Trouble, DIRECTORY, UNKNOWN};
use crate::sys::watch::Watch;
use crate::ui::Wid;

/// Why a place couldn't be shown.
pub struct Fault {
    pub title: String,
    pub text: String,
    pub fix: Fix,
}

impl Fault {
    pub fn new(title: &str, text: impl Into<String>, fix: Fix) -> Self {
        Fault { title: title.into(), text: text.into(), fix }
    }
}

impl From<Trouble> for Fault {
    fn from(t: Trouble) -> Self {
        let (title, text) = t.text();
        let fix = if matches!(t, Trouble::Offline | Trouble::Other(_)) { Fix::Retry } else { Fix::Nothing };
        Fault::new(title, text, fix)
    }
}

impl From<connect::Error> for Fault {
    fn from(e: connect::Error) -> Self {
        use connect::Error::*;
        let (title, fix) = match e {
            Auth(_) => ("You need to sign in again", Fix::Reconnect),
            Offline(_) => ("There\u{2019}s no connection", Fix::Retry),
            NotFound(_) => ("This isn\u{2019}t there any more", Fix::Nothing),
            Denied(_) => ("This account may not see this", Fix::Nothing),
            RateLimited { .. } => ("The service needs a break", Fix::Retry),
            _ => ("This couldn\u{2019}t be opened", Fix::Retry),
        };
        Fault::new(title, e.to_string(), fix)
    }
}

/// Which load of which pane something belongs to.
#[derive(Clone, Copy)]
pub struct Run {
    pub id: u32,
    run: u32,
    /// The place was already open, so what is selected there stays selected.
    same: bool,
}

impl Run {
    pub(super) fn current(p: &super::Pane) -> Self {
        Self { id: p.id, run: p.run, same: true }
    }
    /// Whether the pane still waits for this one.
    pub fn is_of(self, p: &super::pane::Pane) -> bool {
        p.id == self.id && p.run == self.run
    }
    pub fn send(self, tx: &Tx, got: Result<Loaded, Fault>) {
        tx.send(move |app| app.loaded(self, got));
    }
}

/// How long the window may wait for a folder before showing it as loading.
const PATIENCE: Duration = Duration::from_millis(60);
/// Search results beyond this are of no use to anyone.
const MOST_HITS: usize = 3000;
/// Mailboxes can go back for decades.
const MOST_MAIL: usize = 600;

impl App {
    /// Opens a place in the pane that has the keyboard.
    pub fn go(&mut self, place: Place) {
        let id = self.here().id;
        self.go_in(id, place);
    }

    pub fn go_in(&mut self, id: u32, place: Place) {
        let Some(p) = self.pane_by_id(id) else { return };
        if p.place == place && matches!(p.state, State::Ready) {
            self.reload(id);
            return;
        }
        if p.place != place {
            let spot = p.spot();
            p.back.push(spot);
            if p.back.len() > 100 {
                p.back.remove(0);
            }
            p.next.clear();
        }
        self.arrive(id, place, None);
    }

    pub fn go_back(&mut self, forward: bool) {
        let p = self.here_mut();
        let from = if forward { &mut p.next } else { &mut p.back };
        let Some(to) = from.pop() else { return };
        let spot = p.spot();
        if forward {
            p.back.push(spot);
        } else {
            p.next.push(spot);
        }
        let id = p.id;
        self.arrive(id, to.place.clone(), Some(to));
    }

    /// Goes up and selects the folder that was just left.
    pub fn go_up(&mut self) {
        let p = self.here();
        // An archive opened from another one lives in a temporary folder.
        if let Place::Archive { file, inner } = &p.place {
            if inner.is_empty() && file.starts_with(super::copies::open_dir()) {
                if let Some(origin) = p.back.iter().rev().find(|s| !s.place.is_in_archive(file)) {
                    if matches!(origin.place, Place::Archive { .. } | Place::Cloud { .. }) {
                        let spot = origin.clone();
                        self.go_in(p.id, spot.place);
                        self.here_mut().want = spot.name.into_iter().collect();
                        return;
                    }
                }
            }
        }
        let Some(up) = p.place.parent() else { return };
        let (id, from) = (p.id, p.place.leaf());
        self.go_in(id, up);
        if let (Some((p, cfg)), Some(n)) = (self.pane_and_cfg(id), from) {
            p.want = vec![n];
            if p.find_wanted(cfg) {
                p.see = Some(false);
            }
        }
    }

    fn arrive(&mut self, id: u32, place: Place, spot: Option<Spot>) {
        if let Place::Folder(p) = &place {
            self.cfg.visited(&p.to_string_lossy().to_lowercase());
            self.save_at = Some(self.ui.now + 2.0);
        }
        self.focus = Focus::Files;
        self.rename = None;
        if self.dialogs.is_empty() && self.here().id == id {
            // The next page has controls of its own.
            self.ui.focus = Wid::None;
            self.form.fields.clear();
            self.form.seek.clear();
        }
        let spare = self.id();
        let cfg = &self.cfg;
        let Some(t) = self.tabs.iter_mut().find(|t| t.panes.iter().any(|p| p.id == id)) else { return };
        let Some(p) = t.panes.iter_mut().find(|p| p.id == id) else { return };
        // A column that shows this place already is taken over as it is, and what was open until
        // now becomes a column.
        let known = p.view.mode == Mode::Columns && p.place != place && p.swap_column(&mut t.strips, spare, &place, cfg);
        p.place = place;
        p.space = None;
        p.compare = None;
        p.filter.set("");
        p.query = Default::default();
        p.want.clear();
        p.stay.clear();
        p.want_rename = false;
        p.want_first = false;
        p.restore = None;
        p.use_view(cfg);
        if let Some(s) = spot {
            p.want = s.name.into_iter().collect();
            p.restore = Some(s.scroll);
        }
        if !known {
            p.new = true;
            p.watch = None;
            // Until the new list is here the pane is empty, not full of the old folder's files.
            p.show(Loaded { partial: true, ..Default::default() }, cfg, false);
            p.scroll.jump(0.0);
            p.cursor = None;
            p.groups.clear();
        }
        self.load(id, known);
    }

    /// Reads a pane's place again, keeping what is selected.
    pub fn reload(&mut self, id: u32) {
        self.load(id, true);
    }

    /// The same because somebody asked for it.
    pub fn read_again(&mut self, id: u32) {
        let Some(p) = self.pane_by_id(id) else { return };
        p.stay.clear();
        if matches!(p.place, Place::Search { .. }) {
            self.index.is_old();
        }
        self.reload(id);
    }

    pub fn reload_all(&mut self) {
        let ids: Vec<u32> = self.tabs.iter().flat_map(Tab::lists).map(|p| p.id).collect();
        ids.into_iter().for_each(|id| self.reload(id));
    }

    pub fn load(&mut self, id: u32, same: bool) {
        let now = self.ui.now;
        let Some(p) = self.tabs.iter_mut().flat_map(Tab::lists_mut).find(|p| p.id == id) else { return };
        p.cancel.cancel();
        p.cancel = Default::default();
        p.run += 1;
        p.stale = None;
        p.since = now;
        let old = p.helper.take();
        // Someone who unlocks a phone doesn't have to see each attempt.
        let quiet = same && p.place.on_phone() && matches!(p.state, State::Failed { .. });
        let same = same && !p.new;
        if p.place.is_page() {
            // The start page would fill in a moment after it appears the first time.
            p.state = if p.place == Place::Home && !self.home.is_ready() { State::Loading } else { State::Ready };
        } else if !quiet && (!same || p.list.is_empty()) {
            p.state = State::Loading;
        }
        let (run, place, cancel) = (Run { id, run: p.run, same }, p.place.clone(), p.cancel.clone());
        if let Some(h) = old {
            self.tell_helper(Role::Work, h, &Ask::Stop);
        }
        self.hold = Some(Instant::now() + PATIENCE);
        if place.is_page() {
            match place {
                Place::Home => self.read_home(),
                Place::Compare { left, right } => self.load_compare(run, [left, right], cancel),
                Place::Space(dir) => self.load_space(run, dir, cancel),
                _ => {}
            }
            return;
        }
        match place {
            Place::Folder(dir) => self.load_folder(run, dir, cancel),
            Place::Recent => {
                let own = self.cfg.recent.clone();
                self.work.run(move || recent(own, 150), move |app, got| app.loaded(run, Ok(got)));
            }
            Place::Bin => self.work.run(
                || {
                    let bin = fileops::bin::list();
                    Loaded { list: binned(&bin), bin, ..Default::default() }
                },
                move |app, got| app.loaded(run, Ok(got)),
            ),
            Place::Tag(t) => {
                let keys: Vec<String> = self.cfg.tags.iter().filter(|(_, v)| v.contains(&t)).map(|(k, _)| k.clone()).collect();
                self.work.run(
                    move || {
                        // Tags are kept under names in lower case.
                        let paths: Vec<PathBuf> = keys.iter().map(|k| list::real_name(Path::new(k))).collect();
                        Loaded { list: list::from_paths(paths.iter().map(|p| p.as_path())), ..Default::default() }
                    },
                    move |app, got| app.loaded(run, Ok(got)),
                );
            }
            Place::Archive { file, inner } => self.load_archive(run, file, inner),
            Place::Cloud { account, trail } => self.load_cloud(run, account, trail, cancel),
            Place::Net(host) => self.load_network(run, host),
            Place::Search { text, within } => self.load_search(run, text, within, cancel),
            Place::Twins(dir) => self.load_twins(run, dir),
            _ => self.loaded(run, Ok(Loaded::default())),
        }
    }

    fn load_folder(&mut self, run: Run, dir: PathBuf, cancel: Cancel) {
        let slow = self.world.is_slow(&dir);
        // A drive that is being watched can't be ejected.
        let watch = !slow && !self.world.is_removable(&dir) && self.pane_by_id(run.id).is_some_and(|p| p.watch.is_none());
        let tx = self.work.tx.clone();
        let job = move || {
            let before = list::stat(&dir).map(|m| m.modified).unwrap_or(0);
            let r = list::read(&dir, &mut |so_far| {
                if cancel.is_cancelled() {
                    return false;
                }
                run.send(&tx, Ok(Loaded { list: so_far.clone(), partial: true, ..Default::default() }));
                true
            });
            let file = r.is_err() && dir.is_file();
            (r, file, watch.then(|| Watch::new(&dir)).flatten(), before, dir)
        };
        let then = move |app: &mut App, (r, file, w, before, dir): (Result<Listing, Trouble>, bool, Option<Watch>, i64, PathBuf)| {
            let now = app.ui.now;
            if let (true, Some(up), Some(name)) = (file, dir.parent(), dir.file_name()) {
                // Not a folder after all, so show the file in the one it is in.
                if app.pane_by_id(run.id).is_some_and(|p| run.is_of(p)) {
                    app.arrive(run.id, Place::Folder(up.into()), None);
                    if let Some(p) = app.pane_by_id(run.id) {
                        p.want = vec![name.into()];
                    }
                }
                return;
            }
            if let (Some(p), Some(mut w)) = (app.pane_by_id(run.id).filter(|p| p.run == run.run), w) {
                w.start();
                p.watch = Some(w);
                // Something may have changed between reading the folder and watching it.
                if list::stat(&dir).map(|m| m.modified).unwrap_or(0) != before {
                    p.stale = Some(now + 0.1);
                }
            }
            let ok = r.is_ok();
            app.loaded(run, r.map(|list| Loaded { list, ..Default::default() }).map_err(|t| super::network::fault(t, &dir)));
            if ok && app.cfg.folder_sizes {
                app.measure(run, dir);
            }
        };
        if slow {
            self.work.slow(move |tx| {
                let v = job();
                tx.send(move |app| then(app, v));
            });
        } else {
            self.work.run(job, then);
        }
    }

    /// Fills in the sizes in what is open once more, for when the index knows more than before.
    pub fn measure_again(&mut self) {
        if !self.cfg.folder_sizes {
            return;
        }
        let open: Vec<(Run, PathBuf)> = self.tabs.iter().flat_map(|t| &t.panes).filter(|p| matches!(p.state, State::Ready)).filter_map(|p| Some((Run::current(p), p.place.folder()?.to_path_buf()))).collect();
        open.into_iter().for_each(|(run, dir)| self.measure(run, dir));
    }

    /// Fills in how large folders are. The search index already knows, so this costs next to
    /// nothing.
    fn measure(&mut self, run: Run, dir: PathBuf) {
        if self.pane_by_id(run.id).is_none_or(|p| !p.list.entries.iter().any(|e| e.is_dir())) {
            return;
        }
        let index = self.index.open.clone();
        self.work.run(
            move || {
                let ix = index.get();
                let folder = ix.find(&dir)?;
                let sizes: FxMap<Vec<u8>, u64> = ix.children(folder).into_iter().filter_map(|c| ix.info(c)).filter(|i| i.attrs & DIRECTORY != 0).filter_map(|i| Some((i.path.file_name()?.as_encoded_bytes().to_ascii_lowercase(), i.size))).collect();
                Some(sizes)
            },
            move |app, sizes| {
                let App { tabs, cfg, .. } = app;
                let Some(p) = tabs.iter_mut().flat_map(Tab::lists_mut).find(|p| p.id == run.id && p.run == run.run) else { return };
                let Some(sizes) = sizes.filter(|s| !s.is_empty()) else { return };
                for i in 0..p.list.len() {
                    // A link's contents belong to where they really are.
                    if p.list.entries[i].is_dir() && !p.list.entries[i].link {
                        if let Some(&s) = sizes.get(&p.list.name_bytes(i).to_ascii_lowercase()) {
                            p.list.entries[i].size = s;
                        }
                    }
                }
                if p.view.sort == crate::config::Column::Size || p.view.group == crate::config::Group::Size {
                    p.arrange(cfg);
                }
            },
        );
    }

    fn load_archive(&mut self, run: Run, file: PathBuf, inner: String) {
        if !self.world.is_slow(&file) && !self.world.is_removable(&file) && self.pane_by_id(run.id).is_some_and(|p| p.watch.is_none()) {
            let path = file.clone();
            self.work.run(move || path.parent().and_then(Watch::new), move |app, watch| {
                if let (Some(p), Some(mut w)) = (app.pane_by_id(run.id).filter(|p| run.is_of(p)), watch) {
                    w.start();
                    p.watch = Some(w);
                }
            });
        }
        // Forget archives that nobody is looking at any more.
        let open: Vec<PathBuf> = self.tabs.iter().flat_map(|t| &t.panes).filter_map(|p| if let Place::Archive { file, .. } = &p.place { Some(file.clone()) } else { None }).collect();
        self.archives.retain(|a| open.contains(&a.file));
        let known = self.archives.iter().find(|a| a.file == file).cloned();
        let hold = move |app: &mut App, id| {
            if app.pane_by_id(run.id).is_some_and(|p| run.is_of(p)) {
                app.stop_with(run, id);
            } else {
                app.forget(Role::Work, id);
            }
        };
        self.look_inside(file, known, hold, move |app, got| match got {
            Err(f) => app.loaded(run, Err(f)),
            Ok(all) => {
                if !app.pane_by_id(run.id).is_some_and(|p| run.is_of(p)) { return; }
                app.archives.retain(|a| a.file != all.file);
                app.archives.push(all.clone());
                let can = all.read_only.is_none();
                let caps = connect::Caps { search: true, make_dir: can, rename: can, delete: can, ..Default::default() };
                app.work.run(move || {
                    let (folder, search) = super::place::archive_parts(&inner);
                    let (dir, name) = if folder.is_empty() {
                        ("", "")
                    } else {
                        // A typed path can use different letters or lead to a file.
                        let low = folder.to_lowercase();
                        let Some(e) = all.entries.iter().find(|e| e.path == folder).or_else(|| all.entries.iter().find(|e| e.path.to_lowercase() == low)) else {
                            return Err(Fault::new("This folder isn\u{2019}t there any more", "The archive has nothing with that name. Something may have changed it.", Fix::Nothing));
                        };
                        if e.is_dir { (&*e.path, "") } else { e.path.rsplit_once('/').unwrap_or(("", &e.path)) }
                    };
                    let mut note = String::new();
                    let (inner, list) = if let Some(text) = search {
                        let q = super::parse_query(text);
                        if q.text.is_some() {
                            return Err(Fault::new("Can\u{2019}t search inside these files", "Extract the archive first to search file contents.", Fix::Nothing));
                        }
                        let list = super::remote::archive_hits(&all.entries, &all.file, dir, &q, MOST_HITS);
                        if list.len() >= MOST_HITS { note = format!("The first {}", fmt::count(MOST_HITS as u64)); }
                        (format!("{dir}{}{text}", super::remote::FIND), list)
                    } else {
                        (dir.to_string(), super::remote::rows(&all.entries, &all.file, dir))
                    };
                    Ok((Place::Archive { file: all.file, inner }, name.to_string(), Loaded { list, caps, note, ..Default::default() }))
                }, move |app, got| {
                    let Some(p) = app.pane_by_id(run.id).filter(|p| run.is_of(p)) else { return };
                    let loaded = got.map(|(place, name, loaded)| {
                        p.place = place;
                        if !name.is_empty() { p.want = vec![name.into()]; }
                        loaded
                    });
                    app.loaded(run, loaded);
                });
            }
        });
    }

    /// Finds out what is in an archive, unless that is `known`. Only ZIP files are read here. For
    /// everything else there is a large library of Windows, and what strangers made is kept away
    /// from this process then. `hold` gets the number of the request to a helper.
    pub fn look_inside(&mut self, file: PathBuf, known: Option<Catalog>, hold: impl FnOnce(&mut App, u32) + Send + 'static, then: impl FnOnce(&mut App, Result<Catalog, Fault>) + Send + 'static) {
        let fault = |text: String| Fault::new("This archive couldn\u{2019}t be opened", text, Fix::Nothing);
        self.work.run(
            move || {
                let m = list::stat(&file).map_err(Fault::from)?;
                let empty = Catalog { file, size: m.size, modified: m.modified, entries: [].into(), read_only: Some(super::remote::ZIP_ONLY) };
                if let Some(k) = known.filter(|k| (k.size, k.modified, k.read_only == Some(super::remote::READ_ONLY)) == (m.size, m.modified, m.attrs & 1 != 0)) {
                    return Ok((k, true));
                }
                if !archive::is_zip(&empty.file) {
                    return Ok((empty, false));
                }
                let stop = AtomicBool::new(false);
                let all = archive::list(&empty.file, &archive::Control { cancel: &stop, progress: &|_, _, _| {} }).map_err(|e| fault(e.to_string()))?;
                let read_only = if all.iter().any(|e| e.encrypted) {
                    Some(super::remote::PASSWORD)
                } else if !empty.file.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
                    Some(super::remote::ZIP_ONLY)
                } else if archive::has_prefix(&empty.file).map_err(|e| fault(e.to_string()))? {
                    Some("There is a program in front of this ZIP file. It can\u{2019}t be changed.")
                } else if m.attrs & 1 != 0 {
                    Some(super::remote::READ_ONLY)
                } else {
                    None
                };
                Ok((Catalog { entries: all.into(), read_only, ..empty }, true))
            },
            move |app, got: Result<(Catalog, bool), Fault>| {
                let empty = match got {
                    Ok((c, false)) => c,
                    Ok((c, true)) => return then(app, Ok(c)),
                    Err(f) => return then(app, Err(f)),
                };
                let mut left = Some((then, empty.clone()));
                let id = app.ask(Role::Work, Ask::Inside(empty.file), move |app, tell, blob| {
                    if !matches!(tell, Tell::Inside | Tell::Done(_) | Tell::Gone) {
                        return true;
                    }
                    let Some((then, empty)) = left.take() else { return false };
                    match tell {
                        Tell::Inside => app.work.run(
                            move || serde_json::from_slice::<Vec<archive::Entry>>(&blob).map(|all| Catalog { entries: all.into(), ..empty }).map_err(|e| fault(e.to_string())),
                            then,
                        ),
                        Tell::Done(o) => then(app, Err(fault(o.failed.first().map(|f| f.text.clone()).unwrap_or_default()))),
                        _ => then(app, Err(Fault { fix: Fix::Retry, ..fault("Something went wrong while reading it.".into()) })),
                    }
                    false
                });
                hold(app, id);
            },
        );
    }

    fn load_cloud(&mut self, run: Run, account: String, trail: Vec<Step>, cancel: Cancel) {
        let folder = trail.last().map(|s| s.id.clone()).unwrap_or_default();
        let find = folder.strip_prefix(super::remote::FIND).map(String::from);
        let key = format!("{account}|{folder}");
        // Going back shows what was there a moment ago while it is read again.
        if let Some((_, items, caps)) = self.seen.iter().find(|s| s.0 == key) {
            let got = Loaded { list: super::remote::listing(items), caps: *caps, partial: true, ..Default::default() };
            self.loaded(run, Ok(got));
        }
        let mail = self.cfg.accounts.iter().any(|a| a.id == account && a.service.is_mail());
        let most = if mail { MOST_MAIL } else { usize::MAX };
        let source = self.source(&account);
        let phone = account.starts_with(PHONE);
        let fault = move |e: connect::Error| match e {
            connect::Error::Offline(text) if phone => Fault::new("The device isn\u{2019}t ready", text, Fix::Retry),
            connect::Error::Denied(text) if phone => Fault::new("The device doesn\u{2019}t allow this", text, Fix::Nothing),
            e => e.into(),
        };
        self.work.slow(move |tx| {
            let provider = match source.open(&tx) {
                Ok(p) => p,
                Err(e) => return run.send(&tx, Err(fault(e))),
            };
            let mut all: Vec<Item> = Vec::new();
            let mut next = Instant::now() + Duration::from_millis(150);
            let mut sink = |batch: Vec<Item>| {
                all.extend(batch);
                if all.len() >= most {
                    // Belongs to this one load, so stopping it stops nothing else.
                    cancel.cancel();
                }
                if Instant::now() > next {
                    next = Instant::now() + Duration::from_millis(500);
                    // A phone only says what it allows once there is a connection.
                    run.send(&tx, Ok(Loaded { list: super::remote::listing(&all), caps: provider.caps(), partial: true, ..Default::default() }));
                }
            };
            let r = match &find {
                Some(q) => provider.search(q, &cancel, &mut sink),
                None => provider.list(&folder, &cancel, &mut sink),
            };
            let full = all.len() >= most;
            all.truncate(most);
            match r {
                Err(e) if !(full && e == connect::Error::Cancelled) => run.send(&tx, Err(fault(e))),
                _ => {
                    let (list, mut caps) = (super::remote::listing(&all), provider.caps());
                    if find.is_some() {
                        // This is no folder that something could be put in.
                        (caps.upload, caps.make_dir) = (false, false);
                    }
                    let note = if full { format!("The newest {} attachments. Search looks through all of them.", fmt::count(most as u64)) } else { String::new() };
                    tx.send(move |app| {
                        // An old list that comes late would hide what has changed since.
                        if app.pane_by_id(run.id).is_some_and(|p| run.is_of(p)) {
                            app.remember(key, all, caps);
                        }
                        app.loaded(run, Ok(Loaded { list, caps, note, ..Default::default() }));
                    });
                }
            }
        });
    }

    fn load_search(&mut self, run: Run, text: String, within: Option<PathBuf>, cancel: Cancel) {
        let mut q = super::parse_query(&text);
        q.within = within.clone().or(q.within.take());
        if q.is_empty() {
            return self.loaded(run, Ok(Loaded::default()));
        }
        if let Some(words) = q.text.clone() {
            return self.load_grep(run, text, words, q.within);
        }
        let dir = q.within.clone();
        let stay = self.pane_by_id(run.id).map(|p| p.stay.clone()).unwrap_or_default();
        if dir.as_deref().is_some_and(|d| !self.is_indexed(d)) {
            // Nobody keeps a list of what is on this drive, so look through it now.
            let tx = self.work.tx.clone();
            self.work.slow(move |_| {
                let list = super::search::walk(&dir.unwrap_or_default(), &q, MOST_HITS, &cancel, &mut |l| run.send(&tx, Ok(Loaded { list: l.clone(), partial: true, ..Default::default() })));
                let list = super::search::with_renamed(list, &stay);
                let note = if list.len() >= MOST_HITS { format!("The first {}", fmt::count(MOST_HITS as u64)) } else { String::new() };
                run.send(&tx, Ok(Loaded { list, note, ..Default::default() }));
            });
            return;
        }
        let fresh = self.index.is_fresh(self.ui.now);
        // What is on screen stays there until the index knows what has changed since.
        if let Some(p) = self.pane_by_id(run.id).filter(|p| run.same && !fresh && !p.list.is_empty()) {
            p.state = State::Loading;
            return self.update_index();
        }
        let index = self.index.open.clone();
        self.work.run(
            move || {
                let ix = index.get();
                if ix.is_empty() {
                    return None;
                }
                // The index compares paths letter by letter.
                q.within = q.within.map(|d| list::real_name(&d));
                let found = ix.search(&q, MOST_HITS, &AtomicBool::new(false));
                Some((super::search::with_renamed(super::search::listing(&ix, &found), &stay), found.total))
            },
            move |app, got| {
                let ready = got.is_some();
                if !ready && fresh {
                    // This was tried a moment ago. Trying again right away would never end.
                    let why = app.index.problem.clone().unwrap_or_else(|| "Settings show which drives are searched.".into());
                    return app.loaded(run, Err(Fault::new("Your files couldn\u{2019}t be listed", why, Fix::Retry)));
                }
                let (list, total) = got.unwrap_or_default();
                let note = if total > list.len() { format!("The best of {}", fmt::plural(total as u64, "result", "results")) } else { String::new() };
                // Something may have changed since the index was last brought up to date. That takes
                // a moment, and then this runs once more.
                app.loaded(run, Ok(Loaded { list, note, partial: !ready || !fresh, ..Default::default() }));
                if !ready || !fresh {
                    app.update_index();
                }
            },
        );
    }

    /// Looks inside files.
    fn load_grep(&mut self, run: Run, query: String, text: String, within: Option<PathBuf>) {
        let folders: Vec<PathBuf> = match within {
            Some(d) => vec![d],
            // Everything on every drive would take ages, and what people wrote is in here.
            None => self.world.known(crate::sys::drives::Known::Home).map(Path::to_path_buf).into_iter().collect(),
        };
        let mut hits: Vec<(PathBuf, u32, String)> = Vec::new();
        let mut next = self.ui.now + 0.2;
        let id = self.ask(Role::Work, Ask::Grep { folders, query, text, most: 2000 }, move |app, tell, _| {
            let live = app.pane_by_id(run.id).is_some_and(|p| p.run == run.run);
            match tell {
                Tell::Match { path, line, text } => {
                    hits.push((path, line, text));
                    if app.ui.now > next && live {
                        next = app.ui.now + 0.5;
                        app.loaded(run, Ok(Loaded { list: super::search::matches(&hits), partial: true, ..Default::default() }));
                    }
                }
                Tell::Progress { p, .. } => {
                    if let Some(pane) = app.pane_by_id(run.id).filter(|p| p.run == run.run) {
                        pane.note = format!("Looked inside {}", fmt::plural(p.files, "file", "files"));
                    }
                }
                Tell::Done(o) => {
                    let note = format!("Looked inside {}", fmt::plural(o.files, "file", "files"));
                    app.loaded(run, Ok(Loaded { list: super::search::matches(&hits), note, ..Default::default() }));
                    return false;
                }
                Tell::Gone => {
                    app.loaded(run, Err(Fault::new("The search stopped", "Something went wrong while looking inside files.", Fix::Retry)));
                    return false;
                }
                _ => {}
            }
            true
        });
        self.stop_with(run, id);
    }

    fn load_twins(&mut self, run: Run, folder: PathBuf) {
        let mut sets: Vec<(u64, Vec<PathBuf>)> = Vec::new();
        let id = self.ask(Role::Work, Ask::Twins { folder, min: 1 }, move |app, tell, _| {
            match tell {
                Tell::Same { size, files } => sets.push((size, files)),
                Tell::Progress { p, .. } => {
                    if let Some(pane) = app.pane_by_id(run.id).filter(|p| p.run == run.run) {
                        pane.note = if p.total_bytes > 0 { format!("Comparing files: {} of {}", fmt::size(p.bytes), fmt::size(p.total_bytes)) } else { "Looking for files of the same size".into() };
                    }
                }
                Tell::Done(_) | Tell::Gone => {
                    let sets = std::mem::take(&mut sets);
                    app.work.run(move || twins(sets), move |app, got| app.loaded(run, Ok(got)));
                    return false;
                }
                _ => {}
            }
            true
        });
        self.stop_with(run, id);
    }

    /// Ends whatever panes that are going away were still waiting for.
    pub fn let_go(&mut self, panes: Vec<super::pane::Pane>) {
        for p in panes {
            p.cancel.cancel();
            if let Some(h) = p.helper {
                self.tell_helper(Role::Work, h, &Ask::Stop);
            }
        }
    }

    /// Stops a helper's work once its pane goes somewhere else.
    fn stop_with(&mut self, run: Run, id: u32) {
        if let Some(p) = self.pane_by_id(run.id) {
            p.helper = Some(id);
        }
    }

    /// Results of a load, or part of them.
    pub fn loaded(&mut self, run: Run, got: Result<Loaded, Fault>) {
        let cfg = &self.cfg;
        let same = run.same;
        let active = self.here().id == run.id;
        let Some(p) = self.tabs.iter_mut().flat_map(Tab::lists_mut).find(|p| p.id == run.id && p.run == run.run) else { return };
        // What is there already stays until there is more to show than that. Otherwise the list
        // would shrink and lose its selection each time a slow folder is read again.
        if got.as_ref().is_ok_and(|g| g.partial && g.list.len() < p.list.len()) {
            p.state = State::Loading;
            return;
        }
        // The mouse holds on to files, wherever they are listed from now on.
        let held: gfx::FxSet<Vec<u8>> = match &self.grab {
            Grab::Rows { pos, .. } if active && *pos < p.len() => [p.key_of(p.row(*pos))].into_iter().collect(),
            Grab::Marquee { keep, .. } if active => keep.iter().filter(|&&i| i < p.list.len()).map(|&i| p.key_of(i)).collect(),
            _ => Default::default(),
        };
        // A rename belongs to the file, even if the next reading lists it in another row.
        let rename = self.rename.as_ref().filter(|r| r.pane == run.id && r.row < p.list.len()).map(|r| p.key_of(r.row));
        match got {
            Ok(got) => {
                let done = !got.partial;
                p.new &= !done && got.list.is_empty();
                let requested = !p.want.is_empty();
                p.show(got, cfg, same || !p.list.is_empty());
                match &mut self.grab {
                    Grab::Rows { pos, .. } if active => match (0..p.len()).find(|&i| held.contains(&p.key_of(p.row(i)))) {
                        Some(i) => *pos = i,
                        None => (self.grab, self.ui.down) = (Grab::None, Wid::None),
                    },
                    Grab::Marquee { keep, .. } if active => {
                        keep.clear();
                        if !held.is_empty() {
                            keep.extend((0..p.list.len()).filter(|&i| held.contains(&p.key_of(i))));
                        }
                    }
                    _ => {}
                }
                if let Some(r) = self.rename.as_mut().filter(|r| r.pane == run.id) {
                    if let Some(row) = rename.and_then(|k| p.order.iter().find(|&&i| p.key_of(i as usize) == k)) {
                        r.row = *row as usize;
                    } else {
                        self.rename = None;
                        if self.focus == Focus::Rename {
                            self.focus = Focus::Files;
                        }
                    }
                }
                if done {
                    p.helper = None;
                    if let Some(y) = p.restore.take() {
                        p.scroll.content = f32::MAX;
                        p.scroll.jump(y);
                    } else if !same {
                        p.scroll.to = p.scroll.to.max(0.0);
                    }
                    if std::mem::take(&mut p.want_first) && p.picked.count == 0 && p.len() > 0 {
                        p.pick_only(p.cursor.unwrap_or(0));
                    }
                }
                if p.view.mode == Mode::Details && p.cursor.is_none() && !p.order.is_empty() && done && !same {
                    p.anchor = 0;
                }
                if p.want_rename && p.want.is_empty() {
                    p.want_rename = false;
                    if active && requested && p.cursor.is_some() && self.focus == Focus::Files && self.dialogs.is_empty() && self.menu.is_none() {
                        self.start_rename();
                    }
                }
                if done { self.read_git(run, same); }
            }
            Err(f) => {
                p.show(Loaded::default(), cfg, false);
                if active && matches!(self.grab, Grab::Rows { .. } | Grab::Marquee { .. }) {
                    (self.grab, self.ui.down) = (Grab::None, Wid::None);
                }
                p.state = State::Failed { title: f.title, text: f.text, fix: f.fix };
                // Someone may be unlocking the phone right now, and nothing says when that is done.
                let waits = |id: &str| f.fix == Fix::Retry && self.world.phones.iter().any(|p| p.id == id);
                if matches!(&p.place, Place::Cloud { account, .. } if account.strip_prefix(PHONE).is_some_and(waits)) {
                    p.stale = Some(self.ui.now + 3.0);
                }
                p.watch = None;
                p.helper = None;
                if rename.is_some() {
                    self.finish_rename(false);
                }
            }
        }
    }

    /// Reads the folders on screen again that can't be watched, such as those on a USB stick.
    pub fn read_unwatched(&mut self) {
        let on_screen = &self.tabs[self.tab].panes;
        let ids: Vec<u32> = on_screen.iter().filter(|p| matches!(p.place, Place::Folder(_) | Place::Archive { .. }) && p.watch.is_none() && matches!(p.state, State::Ready)).map(|p| p.id).collect();
        ids.into_iter().for_each(|id| self.reload(id));
    }

    /// Asks every watched folder whether it changed.
    pub fn check_watches(&mut self) {
        let now = self.ui.now.max(0.0);
        self.keeper.check_watches(now);
        self.desktop.check_watches();
        for p in self.tabs.iter_mut().flat_map(Tab::lists_mut) {
            if p.watch.as_mut().is_some_and(|w| w.changed()) {
                // Programs often change many files in a row, so give them a moment to finish.
                p.stale = p.stale.or(Some(now + 0.15));
            }
        }
    }
}

/// Where the search index is kept.
pub fn index_dir() -> PathBuf {
    Config::local_dir().join("index")
}

/// Files opened from here, together with the ones Windows remembers for other programs.
pub fn recent(own: Vec<Opened>, most: usize) -> Loaded {
    let mut all: Vec<(Ticks, PathBuf)> = own.into_iter().map(|o| (o.at, o.path)).collect();
    if let Some(dir) = std::env::var_os("APPDATA").map(|a| Path::new(&a).join("Microsoft\\Windows\\Recent")) {
        let l = list::read(&dir, &mut |_| true).unwrap_or_default();
        let mut links: Vec<(Ticks, PathBuf)> = (0..l.len()).filter(|&i| l.ext(i).eq_ignore_ascii_case(b"lnk")).map(|i| (l.entries[i].modified, l.path(i))).collect();
        links.sort_by_key(|l| std::cmp::Reverse(l.0));
        all.extend(links.into_iter().take(most).filter_map(|(t, p)| Some((t, crate::sys::lnk::target(&p)?))));
    }
    all.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out = Listing::default();
    let mut seen: FxMap<PathBuf, u32> = FxMap::default();
    let mut had = gfx::FxSet::default();
    for (at, p) in all {
        if !had.insert(super::run::path_key(&p)) || p.as_os_str().as_encoded_bytes().starts_with(b"\\\\") {
            // A network that isn't there can take half a minute to say so.
            continue;
        }
        let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { continue };
        let Ok(mut m) = list::stat(&p) else { continue };
        if m.attrs & DIRECTORY != 0 {
            continue;
        }
        m.modified = at;
        m.dir = *seen.entry(dir.to_path_buf()).or_insert_with(|| {
            out.dirs.push(dir.to_path_buf());
            out.dirs.len() as u32 - 1
        });
        out.push_os(name, m);
    }
    Loaded { list: out, ..Default::default() }
}

/// Deleted things under the names and in the folders they had.
fn binned(all: &[Binned]) -> Listing {
    let mut out = Listing::default();
    let mut seen: FxMap<PathBuf, u32> = FxMap::default();
    for b in all {
        let dir = b.original.parent().map(Path::to_path_buf).unwrap_or_default();
        let at = *seen.entry(dir.clone()).or_insert_with(|| {
            out.dirs.push(dir);
            out.dirs.len() as u32 - 1
        });
        let name = b.original.file_name().unwrap_or(b.original.as_os_str());
        out.push_os(name, Meta { size: b.size, modified: b.deleted as i64, attrs: if b.is_dir { DIRECTORY } else { 0 }, dir: at, ..Default::default() });
    }
    out
}

/// Groups of files with the same contents, the ones that waste the most space first.
fn twins(mut sets: Vec<(u64, Vec<PathBuf>)>) -> Loaded {
    let waste = |s: &(u64, Vec<PathBuf>)| s.0 * (s.1.len() as u64).saturating_sub(1);
    sets.sort_by_key(|s| std::cmp::Reverse(waste(s)));
    let mut total = 0;
    let mut out = Loaded::default();
    let mut paths: Vec<PathBuf> = Vec::new();
    for (size, files) in sets {
        // Some may be gone already.
        let mut files: Vec<(Ticks, PathBuf)> = files.into_iter().filter_map(|f| Some((list::stat(&f).ok()?.created, f))).collect();
        if files.len() < 2 {
            continue;
        }
        // The oldest is most likely the original.
        files.sort();
        total += size * (files.len() as u64 - 1);
        out.sets.push(Section { start: paths.len(), title: format!("{} copies of {}", files.len(), fmt::size(size)) });
        paths.extend(files.into_iter().map(|f| f.1));
    }
    out.list = list::from_paths(paths.iter().map(|p| p.as_path()));
    if total > 0 {
        out.note = format!("{} could be freed", fmt::size(total));
    }
    out
}

/// A size as listings keep it.
pub fn size_or_unknown(n: Option<u64>) -> u64 {
    n.unwrap_or(UNKNOWN)
}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::*;

    /// A reading of the same folder in which these files are.
    fn again(s: &Stage, names: &[&str], partial: bool) -> Result<Loaded, Fault> {
        let mut list = Listing::of(s.1.clone());
        names.iter().for_each(|n| list.push(n, Meta::default()));
        Ok(Loaded { list, partial, ..Default::default() })
    }

    #[test]
    fn pictures_are_a_grid_in_a_new_tab_too() {
        let mut s = Stage::new("new-tab-grid", &["a.jpg", "b.jpg", "c.jpg", "d.png", "x/e.txt"]);
        assert_eq!(s.0.here().view.mode, Mode::Grid);
        s.0.add_tab(vec![Place::Folder(s.1.join("x")), Place::Folder(s.1.clone())], true);
        s.settle();
        let modes = |s: &Stage| s.0.tabs[s.0.tab].panes.iter().map(|p| p.view.mode).collect::<Vec<_>>();
        assert_eq!(modes(&s), [Mode::Details, Mode::Grid]);
        // Reading it again leaves what somebody has changed since.
        s.0.tabs[1].panes[1].view.mode = Mode::Details;
        s.0.reload_all();
        s.settle();
        assert_eq!(modes(&s), [Mode::Details, Mode::Details]);
    }

    #[test]
    fn path_of_a_file_shows_it_in_its_folder() {
        let mut s = Stage::new("file-as-folder", &["a", "b"]);
        s.0.go(Place::Folder(s.1.join("b")));
        s.settle();
        let p = s.0.here();
        assert_eq!((p.place.folder(), p.chosen_paths()), (Some(s.1.as_path()), vec![s.1.join("b")]));
        assert!(matches!(p.state, State::Ready));
    }

    #[test]
    fn mouse_holds_the_same_files() {
        let mut s = Stage::new("held-reload", &["a", "b"]);
        let (more, fewer) = (again(&s, &["0", "a", "b"], false), again(&s, &["0", "a"], false));
        let a = &mut s.0;
        a.grab = Grab::Marquee { side: 0, from: (0.0, 0.0), keep: vec![1] };
        a.loaded(Run::current(a.here()), more);
        assert!(a.grab == Grab::Marquee { side: 0, from: (0.0, 0.0), keep: vec![2] });
        let press = |pos| Grab::Rows { side: 0, pos, at: (0.0, 0.0), was_picked: false, right: false };
        a.grab = press(1);
        a.loaded(Run::current(a.here()), fewer);
        assert!(a.grab == press(1));
        let gone = again(&s, &["0"], false);
        s.0.loaded(Run::current(s.0.here()), gone);
        assert!(s.0.grab == Grab::None);
    }

    #[test]
    fn list_stays_while_it_is_read_again() {
        let mut s = Stage::new("partial-reload", &["a", "b", "c"]);
        s.0.here_mut().pick_all();
        let (part, all) = (again(&s, &["a"], true), again(&s, &["a", "b"], false));
        let run = Run::current(s.0.here());
        s.0.loaded(run, part);
        assert_eq!((s.0.here().len(), s.0.here().picked.count), (3, 3));
        assert!(matches!(s.0.here().state, State::Loading));
        s.0.loaded(run, all);
        assert_eq!((s.0.here().len(), s.0.here().picked.count), (2, 2));
        assert!(matches!(s.0.here().state, State::Ready));
    }

    #[test]
    fn replacement_file_does_not_inherit_folder_rename() {
        let mut s = Stage::new("folder-replaced", &["work/inside"]);
        s.0.here_mut().pick_only(0);
        s.0.start_rename();
        assert!(s.0.rename.is_some());
        let got = again(&s, &["work"], false);
        s.0.loaded(Run::current(s.0.here()), got);
        assert!(s.0.rename.is_none());
        assert!(s.0.here().chosen().is_empty());
    }
    #[test]
    fn reload_tracks_rename() {
        let mut s = Stage::new("rename-reorder", &["b"]);
        let got = again(&s, &["a", "b"], false);
        let a = &mut s.0;
        a.here_mut().pick_only(0);
        a.start_rename();
        a.typed('z');
        a.loaded(Run::current(a.here()), got);
        let r = a.rename.as_ref().unwrap();
        assert_eq!(a.here().list.name(r.row), "b");
        assert_eq!(r.field.text, "z");
        a.loaded(Run::current(a.here()), Ok(Loaded::default()));
        assert!(a.rename.is_none() && a.focus == Focus::Files);
    }

    #[test]
    fn background_creation_keeps_focus() {
        let mut s = Stage::new("rename-background", &["a"]);
        let a = &mut s.0;
        let run = Run::current(a.here());
        a.here_mut().want_rename = true;
        a.here_mut().want = vec!["new".into()];
        a.add_tab(vec![Place::Folder(s.1.clone())], true);
        s.settle();
        s.0.here_mut().pick_only(0);
        let got = again(&s, &["new"], false);
        s.0.loaded(run, got);
        assert!(s.0.rename.is_none());
    }

    #[test]
    fn duplicates_are_grouped_by_what_they_waste() {
        let dir = std::env::temp_dir().join(format!("twins-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |n: &str, len: usize| {
            std::fs::write(dir.join(n), vec![0; len]).unwrap();
            dir.join(n)
        };
        let got = twins(vec![(5, vec![file("a", 5), file("b", 5), file("c", 5)]), (100, vec![file("x", 100), file("y", 100)])]);
        assert_eq!(got.sets, [Section { start: 0, title: "2 copies of 100 bytes".into() }, Section { start: 2, title: "3 copies of 5 bytes".into() }]);
        assert_eq!((got.list.len(), got.note.as_str()), (5, "110 bytes could be freed"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deleted_things_keep_their_old_place() {
        let b = |p: &str, dir: bool| Binned { original: p.into(), stored: "C:\\$Recycle.Bin\\x".into(), deleted: 5, size: 9, is_dir: dir };
        let l = binned(&[b("C:\\a\\x.txt", false), b("C:\\a\\sub", true), b("D:\\y.png", false)]);
        assert_eq!((l.dirs.len(), l.path(0), l.path(2)), (2, "C:\\a\\x.txt".into(), "D:\\y.png".into()));
        assert!(l.entries[1].is_dir() && l.entries[0].modified == 5);
    }

    #[test]
    fn deleted_twice_from_one_place() {
        let b = |n: u32| Binned { original: "C:\\a\\x.txt".into(), stored: format!("C:\\$Recycle.Bin\\{n}").into(), deleted: 5, size: 9, is_dir: false };
        let got = |all: &[u32]| {
            let bin: Vec<Binned> = all.iter().map(|&n| b(n)).collect();
            Loaded { list: binned(&bin), bin, ..Loaded::default() }
        };
        let mut s = super::super::stage::Stage::new("deleted-twice", &[]);
        let cfg = crate::config::Config::default();
        let p = s.0.here_mut();
        p.place = Place::Bin;
        p.show(got(&[1, 2, 3]), &cfg, false);
        p.pick_only(1);
        let stored = |p: &super::super::pane::Pane| p.picked.iter().map(|i| p.bin[i].stored.clone()).collect::<Vec<_>>();
        let had = stored(p);
        // Only the same one stays selected when the bin is read again, wherever it is by now.
        p.show(got(&[3, 2, 1]), &cfg, true);
        assert_eq!(stored(p), had);
        p.show(got(&[9]), &cfg, true);
        assert!(stored(p).is_empty());
    }
}
