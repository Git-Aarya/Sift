//! Opening places. Nothing here waits: a load runs on another thread and shows up when it is done.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::pane::{Fix, Loaded, Spot, State};
use super::place::Place;
use super::{App, Focus};
use crate::config::Mode;
use crate::sys::list::{self, Trouble};
use crate::sys::watch::Watch;

/// Why a place couldn't be shown.
pub struct Fault {
    pub title: String,
    pub text: String,
    pub fix: Fix,
}

impl From<Trouble> for Fault {
    fn from(t: Trouble) -> Self {
        let (title, text) = t.text();
        let fix = if matches!(t, Trouble::Offline | Trouble::Other(_)) { Fix::Retry } else { Fix::Nothing };
        Fault { title: title.into(), text: text.into(), fix }
    }
}

/// How long the window may wait for a folder before showing it as loading.
const PATIENCE: Duration = Duration::from_millis(60);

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
        let Some(up) = p.place.parent() else { return };
        let from = p.place.folder().and_then(Path::file_name).map(|n| n.to_os_string());
        let id = p.id;
        self.go_in(id, up);
        if let (Some(p), Some(n)) = (self.pane_by_id(id), from) {
            p.want = vec![n];
        }
    }

    fn arrive(&mut self, id: u32, place: Place, spot: Option<Spot>) {
        if let Place::Folder(p) = &place {
            self.cfg.visited(&p.to_string_lossy().to_lowercase());
            self.save_at = Some(self.ui.now + 2.0);
        }
        self.focus = Focus::Files;
        self.rename = None;
        let cfg = &self.cfg;
        let Some(p) = self.tabs.iter_mut().flat_map(|t| &mut t.panes).find(|p| p.id == id) else { return };
        p.place = place;
        p.watch = None;
        p.filter.set("");
        p.query = Default::default();
        p.want.clear();
        p.restore = None;
        p.use_view(cfg);
        if let Some(s) = spot {
            p.want = s.name.into_iter().collect();
            p.restore = Some(s.scroll);
        }
        // Until the new list is here the pane is empty, not full of the old folder's files.
        p.show(Loaded { partial: true, ..Default::default() }, cfg, false);
        p.scroll.jump(0.0);
        p.cursor = None;
        p.groups.clear();
        self.load(id, false);
    }

    /// Reads a pane's place again, keeping what is selected.
    pub fn reload(&mut self, id: u32) {
        self.load(id, true);
    }

    pub fn reload_all(&mut self) {
        let ids: Vec<u32> = self.tabs.iter().flat_map(|t| &t.panes).map(|p| p.id).collect();
        ids.into_iter().for_each(|id| self.reload(id));
    }

    fn load(&mut self, id: u32, same: bool) {
        let now = self.ui.now;
        let Some(p) = self.tabs.iter_mut().flat_map(|t| &mut t.panes).find(|p| p.id == id) else { return };
        p.cancel.cancel();
        p.cancel = Default::default();
        p.run += 1;
        p.stale = None;
        p.since = now;
        if p.place.is_page() {
            p.state = State::Ready;
            return;
        }
        if !same || p.list.is_empty() {
            p.state = State::Loading;
        }
        let (run, place, cancel) = (p.run, p.place.clone(), p.cancel.clone());
        self.hold = Some(Instant::now() + PATIENCE);
        match place {
            Place::Folder(dir) => {
                let slow = self.world.is_slow(&dir);
                let watch = p.watch.is_none() && !slow;
                let tx = self.work.tx.clone();
                let job = move || {
                    let before = list::stat(&dir).map(|m| m.modified).unwrap_or(0);
                    let r = list::read(&dir, &mut |so_far| {
                        if cancel.is_cancelled() {
                            return false;
                        }
                        let list = so_far.clone();
                        tx.send(move |app| app.loaded(id, run, same, Ok(Loaded { list, partial: true, ..Default::default() })));
                        true
                    });
                    (r, watch.then(|| Watch::new(&dir)).flatten(), before, dir)
                };
                let then = move |app: &mut App, (r, w, before, dir): (Result<list::Listing, Trouble>, Option<Watch>, i64, PathBuf)| {
                    let now = app.ui.now;
                    if let (Some(p), Some(mut w)) = (app.pane_by_id(id).filter(|p| p.run == run), w) {
                        w.start();
                        p.watch = Some(w);
                        // Something may have changed between reading the folder and watching it.
                        if list::stat(&dir).map(|m| m.modified).unwrap_or(0) != before {
                            p.stale = Some(now + 0.1);
                        }
                    }
                    app.loaded(id, run, same, r.map(|list| Loaded { list, ..Default::default() }).map_err(Into::into));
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
            _ => self.loaded(id, run, same, Ok(Loaded::default())),
        }
    }

    /// Results of a load, or part of them.
    pub fn loaded(&mut self, id: u32, run: u32, same: bool, got: Result<Loaded, Fault>) {
        let cfg = &self.cfg;
        let Some(p) = self.tabs.iter_mut().flat_map(|t| &mut t.panes).find(|p| p.id == id && p.run == run) else { return };
        match got {
            Ok(got) => {
                let done = !got.partial;
                p.show(got, cfg, same || !p.list.is_empty());
                if done {
                    if let Some(y) = p.restore.take() {
                        p.scroll.content = f32::MAX;
                        p.scroll.jump(y);
                    } else if !same {
                        p.scroll.to = p.scroll.to.max(0.0);
                    }
                }
                if p.view.mode == Mode::Details && p.cursor.is_none() && !p.order.is_empty() && done && !same {
                    p.anchor = 0;
                }
                if std::mem::take(&mut p.want_rename) && p.cursor.is_some() {
                    self.start_rename();
                }
            }
            Err(f) => {
                p.show(Loaded::default(), cfg, false);
                p.state = State::Failed { title: f.title, text: f.text, fix: f.fix };
                p.watch = None;
            }
        }
    }

    /// Asks every watched folder whether it changed.
    pub fn check_watches(&mut self) {
        let now = self.ui.now.max(0.0);
        for p in self.tabs.iter_mut().flat_map(|t| &mut t.panes) {
            if p.watch.as_mut().is_some_and(|w| w.changed()) {
                // Programs often change many files in a row, so give them a moment to finish.
                p.stale = p.stale.or(Some(now + 0.15));
            }
        }
    }
}
