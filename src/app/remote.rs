//! Things that aren't files on this PC: parts of archives, and items in connected accounts.
//! Nothing here is written to disk unless someone opens a file or copies it somewhere.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use connect::phone::Phone;
use connect::{Account, Cancel, Caps, Item, Provider, SecretStore, Service};
use fileops::Progress;
use gfx::FxMap;

use super::copies::{open_dir, seal};
use super::dialog::Dialog;
use super::jobs::{name_of, things};
use super::load::size_or_unknown;
use super::pane::Pane;
use super::place::{Place, Step, PHONE, PUBLIC_GITHUB};
use super::undo::Change;
use super::work::Tx;
use super::App;
use crate::config::Config;
use crate::helper::{Ask, Failure, Outcome};
use crate::sys::fmt;
use crate::sys::list::{Listing, Meta, DIRECTORY};
use crate::ui::glyph;

/// Starts the name of a step in a trail that is a search and not a folder.
pub const FIND: &str = "\u{1}find:";

/// What to do with files once they are here.
/// What to do with the files that came, and whether nothing is missing.
pub type Then = Rc<dyn Fn(&mut App, Vec<PathBuf>, bool)>;

/// What is in an archive, kept while one of its folders is open.
#[derive(Clone)]
pub struct Catalog {
    pub file: PathBuf,
    pub size: u64,
    pub modified: i64,
    pub entries: Arc<[archive::Entry]>,
    pub read_only: Option<&'static str>,
}

pub const ZIP_ONLY: &str = "Files can only be added to ZIP archives.";
pub const READ_ONLY: &str = "This archive is read-only, so it can\u{2019}t be changed.";
pub const PASSWORD: &str = "This archive has a password, so it can\u{2019}t be changed.";

impl App {
    pub fn archive_limit(&self, file: &Path) -> Option<&'static str> {
        if !file.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
            return Some(ZIP_ONLY);
        }
        self.archives.iter().find(|a| a.file == file).and_then(|a| a.read_only)
    }
}

/// Things to get out of an archive or an account.
#[derive(Clone)]
pub enum Inner {
    Zip { file: PathBuf, inner: Vec<String> },
    Cloud { account: String, items: Vec<Item> },
}

impl Inner {
    /// What is selected, when it isn't on this PC.
    pub fn of(p: &Pane) -> Option<Inner> {
        Self::at(p, &p.chosen())
    }
    pub fn at(p: &Pane, positions: &[usize]) -> Option<Inner> {
        if positions.is_empty() {
            return None;
        }
        match &p.place {
            Place::Archive { file, .. } => {
                let inner = positions.iter().map(|&c| archive_path(file, &p.path(c))).collect::<Option<_>>()?;
                Some(Inner::Zip { file: file.clone(), inner })
            }
            Place::Cloud { account, .. } => Some(Inner::Cloud { account: account.clone(), items: positions.iter().filter_map(|&c| p.list.remote.get(p.row(c)).cloned()).collect() }),
            _ => None,
        }
    }
    /// What the files will be called, as far as that is known.
    pub fn names(&self) -> Vec<String> {
        let last = |s: &str| connect::safe_file_name(s.trim_end_matches('/').rsplit('/').next().unwrap_or(s));
        match self {
            Inner::Zip { inner, .. } => inner.iter().map(|i| last(i)).collect(),
            Inner::Cloud { items, .. } => items.iter().map(|i| last(&i.name)).collect(),
        }
    }
    /// "“a.txt”" or "3 items".
    pub fn what(&self) -> String {
        match self {
            Inner::Zip { inner, .. } => things(&inner.iter().map(PathBuf::from).collect::<Vec<_>>()),
            Inner::Cloud { items, .. } => things(&items.iter().map(|i| PathBuf::from(&i.name)).collect::<Vec<_>>()),
        }
    }
}

pub fn archive_path(file: &Path, path: &Path) -> Option<String> {
    Some(path.strip_prefix(file).ok()?.to_string_lossy().replace('\\', "/"))
}

pub fn archive_hits(entries: &[archive::Entry], file: &Path, folder: &str, q: &index::Query, limit: usize) -> Listing {
    let mut out = Listing::default();
    let mut dirs = FxMap::default();
    let mut sizes: FxMap<&str, u64> = FxMap::default();
    let below = |path: &str| folder.is_empty() || path.strip_prefix(folder).is_some_and(|s| s.starts_with('/'));
    for e in entries.iter().filter(|e| !e.is_dir && below(&e.path)) {
        let mut path = e.path.as_str();
        while let Some((parent, _)) = path.rsplit_once('/') {
            if parent == folder { break; }
            let n = sizes.entry(parent).or_default();
            *n = n.saturating_add(e.size);
            path = parent;
        }
    }
    for e in entries.iter().filter(|e| below(&e.path)) {
        let (parent, name) = e.path.rsplit_once('/').unwrap_or(("", &e.path));
        let size = if e.is_dir { sizes.get(e.path.as_str()).copied().unwrap_or(0) } else { e.size };
        let modified = fmt::from_unix(e.modified);
        let attrs = if e.is_dir { DIRECTORY } else { 0 };
        let ext = if e.is_dir { &[][..] } else { crate::sys::list::extension(name.as_bytes()) };
        if q.matches(name.as_bytes(), ext, size, modified as u64, attrs) {
            let dir = *dirs.entry(parent).or_insert_with(|| {
                out.dirs.push(Place::path_in(file, parent));
                out.dirs.len() as u32 - 1
            });
            out.push(name, Meta { size, modified, attrs, dir, ..Default::default() });
            if out.len() >= limit { break; }
        }
    }
    out
}

/// One folder of an archive as rows.
pub fn rows(entries: &[archive::Entry], file: &Path, inner: &str) -> Listing {
    let mut out = Listing::of(Place::path_in(file, inner));
    fn rest<'a>(path: &'a str, inner: &str) -> Option<&'a str> {
        if inner.is_empty() {
            Some(path)
        } else {
            path.strip_prefix(inner)?.strip_prefix('/')
        }
    }
    let mut sizes: FxMap<&str, u64> = FxMap::default();
    for e in entries.iter().filter(|e| !e.is_dir) {
        if let Some((top, _)) = rest(&e.path, inner).and_then(|r| r.split_once('/')) {
            let size = sizes.entry(top).or_default();
            *size = size.saturating_add(e.size);
        }
    }
    for e in entries {
        let Some(name) = rest(&e.path, inner).filter(|n| !n.is_empty() && !n.contains('/')) else { continue };
        let size = if e.is_dir { sizes.get(name).copied().unwrap_or(0) } else { e.size };
        out.push(name, Meta { size, modified: fmt::from_unix(e.modified), attrs: if e.is_dir { DIRECTORY } else { 0 }, ..Default::default() });
    }
    out
}

/// Items of an account as rows.
pub fn listing(items: &[Item]) -> Listing {
    let mut out = Listing::default();
    for i in items {
        out.push(&i.name, Meta { size: size_or_unknown(i.size), modified: fmt::from_unix(i.modified), attrs: if i.is_dir { DIRECTORY } else { 0 }, ..Default::default() });
    }
    out.remote = items.to_vec();
    out
}

/// How to get at an account from another thread.
pub struct Source {
    id: String,
    known: Option<Arc<dyn Provider>>,
    account: Option<Account>,
}

impl Source {
    pub fn open(self, tx: &Tx) -> connect::Result<Arc<dyn Provider>> {
        if let Some(p) = self.known {
            return Ok(p);
        }
        let p = match (&self.account, self.id.strip_prefix(PUBLIC_GITHUB), self.id.strip_prefix(PHONE)) {
            (Some(a), ..) => connect::open(a, &secrets())?,
            (None, Some(owner), _) => connect::github::public(owner),
            (None, _, Some(phone)) => connect::phone::open(phone),
            _ => return Err(connect::Error::Auth("This account isn\u{2019}t connected any more.".into())),
        };
        let (id, keep) = (self.id, p.clone());
        tx.send(move |app| {
            if self.account.as_ref().is_some_and(|a| !app.cfg.accounts.contains(a)) {
                return;
            }
            app.clouds.entry(id).or_insert(keep);
        });
        Ok(p)
    }
}

/// Where sign-ins are kept, encrypted for this Windows user.
pub fn secrets() -> SecretStore {
    SecretStore::new(Config::dir().join("accounts"))
}

impl App {
    pub fn source(&self, account: &str) -> Source {
        Source { id: account.into(), known: self.clouds.get(account).cloned(), account: self.cfg.accounts.iter().find(|a| a.id == account).cloned() }
    }

    /// Keeps the last few lists from accounts, in memory only.
    pub fn remember(&mut self, key: String, items: Vec<Item>, caps: Caps) {
        self.seen.retain(|s| s.0 != key);
        self.seen.push((key, items, caps));
        while self.seen.len() > 12 || self.seen.len() > 1 && self.seen.iter().map(|s| s.1.len()).sum::<usize>() > 20_000 {
            self.seen.remove(0);
        }
    }

    /// Something in an account changed: forget what it looked like and read it again.
    pub fn account_changed(&mut self, account: &str) {
        let start = format!("{account}|");
        self.seen.retain(|s| !s.0.starts_with(&start));
        let now = self.ui.now;
        for p in self.tabs.iter_mut().flat_map(super::Tab::lists_mut) {
            if matches!(&p.place, Place::Cloud { account: a, .. } if a == account) {
                p.stale = Some(now);
            }
        }
    }

    /// Phones came or went. What is open of them is read again.
    pub fn phones_changed(&mut self, before: &[Phone]) {
        let now = &self.world.phones;
        let gone = before.iter().filter(|b| now.iter().all(|a| a.id != b.id));
        let new = now.iter().filter(|a| before.iter().all(|b| b.id != a.id));
        let all: Vec<String> = gone.chain(new).map(|p| format!("{PHONE}{}", p.id)).collect();
        for id in all {
            // The connection ended together with the cable.
            self.clouds.remove(&id);
            self.account_changed(&id);
        }
    }

    /// Does something in an account on another thread.
    pub fn on_account<T: Send + 'static>(&mut self, account: &str, job: impl FnOnce(&dyn Provider) -> connect::Result<T> + Send + 'static, then: impl FnOnce(&mut App, connect::Result<T>) + Send + 'static) {
        let source = self.source(account);
        self.work.slow(move |tx| {
            let r = source.open(&tx).and_then(|p| job(&*p));
            tx.send(move |app| then(app, r));
        });
    }

    // Out of an archive or account

    /// Copies things from inside something into a folder. With `moving` they go away where they
    /// were, once all of it is here.
    pub fn bring_out(&mut self, inner: Inner, to: PathBuf, moving: bool) {
        let (what, dest, from) = (format!("copying {}", inner.what()), to.clone(), inner.clone());
        let then: Then = Rc::new(move |app, made, whole| {
            app.want_paths(&made);
            app.touch(std::slice::from_ref(&dest));
            if moving && whole {
                // These are the only ones left now, so there is nothing to undo.
                return match from.clone() {
                    Inner::Cloud { account, items } => app.erase_remote(account, items),
                    Inner::Zip { file, inner } => app.change_zip(format!("Deleting {} from {}", from.what(), name_of(&file)), file, archive::Change::Remove(inner), Vec::new(), |_| {}),
                };
            }
            if moving {
                app.warn("Not everything arrived, so nothing was deleted where it came from.");
            }
            app.did(what.clone(), Change::New(made));
        });
        self.fetch(inner, to, then);
    }

    pub fn fetch(&mut self, inner: Inner, to: PathBuf, then: Then) {
        match inner {
            Inner::Zip { file, inner } => self.unzip(file, inner, to, then),
            Inner::Cloud { account, items } => self.download(account, items, to, then),
        }
    }

    fn unzip(&mut self, file: PathBuf, inner: Vec<String>, to: PathBuf, then: Then) {
        let what = Inner::Zip { file: file.clone(), inner: inner.clone() }.what();
        let ask = Ask::Extract { archives: vec![file.clone()], inner: inner.clone(), to: Some(to.clone()), password: self.passwords.get(&file).cloned() };
        self.start(format!("Extracting {what}"), glyph::ZIP, ask, move |app, o| {
            if let Some(wrong) = o.password {
                let f = file.clone();
                return app.ask_password(&f, wrong, move |app| app.unzip(file.clone(), inner.clone(), to.clone(), then.clone()));
            }
            app.say_failures("Some files couldn\u{2019}t be extracted", &o);
            let whole = o.failed.is_empty() && !o.stopped && o.skipped == 0;
            let made: Vec<PathBuf> = o.done.into_iter().map(|d| d.1).collect();
            if !made.is_empty() {
                then(app, made, whole);
            }
        });
    }

    /// Asks for an archive's password and remembers it until the window closes.
    pub fn ask_password(&mut self, file: &Path, wrong: bool, then: impl Fn(&mut App) + 'static) {
        let key = file.to_path_buf();
        self.passwords.remove(file);
        let note = if wrong { "That password didn\u{2019}t work. Check the capital letters and try again." } else { "What is in this archive is encrypted." };
        let d = Dialog::new(format!("Password for {}", name_of(file)), glyph::LOCK, move |app| {
            app.f_note(note);
            app.f_gap(12.0);
            app.f_field("Password", "password", "");
        })
        .secret("password")
        .ready(|app| !app.said("password").is_empty())
        .ok("Unlock", move |app| {
            let p = app.said("password");
            app.passwords.insert(key.clone(), p);
            then(app);
        });
        self.queue_dialog(d);
    }

    fn download(&mut self, account: String, items: Vec<Item>, to: PathBuf, then: Then) {
        let what = Inner::Cloud { account: account.clone(), items: items.clone() }.what();
        let cancel = Cancel::new();
        let phone = account.starts_with(PHONE);
        let id = if phone { self.own_job(format!("Copying {what}"), glyph::COPY, cancel.clone()) } else { self.own_job(format!("Downloading {what}"), glyph::DOWNLOAD, cancel.clone()) };
        // The rest happens on this thread again, when the files are here.
        self.after.insert(id, then);
        // Windows treats files from strangers with more care once they are marked.
        let service = self.cfg.accounts.iter().find(|a| a.id == account).map(|a| a.service);
        let web = !phone && service.is_none_or(|s| s.is_mail() || s == Service::GitHub);
        let source = self.source(&account);
        self.work.slow(move |tx| {
            let total = items.iter().filter_map(|i| i.size).fold(0, u64::saturating_add);
            let mut t = Trip { web, ..Trip::new(tx.clone(), id, cancel, total, items.len() as u64) };
            let made: Vec<PathBuf> = match source.open(&tx) {
                Ok(p) => items.iter().filter_map(|i| t.down(&*p, i, &to)).collect(),
                Err(e) => {
                    t.fail(PathBuf::new(), e);
                    Vec::new()
                }
            };
            let whole = t.failed.is_empty() && !t.cancel.is_cancelled() && made.len() == items.len();
            let failed = t.failed;
            tx.send(move |app| {
                app.end_job(id);
                let then = app.after.remove(&id);
                app.say_failures(if phone { "Some of it couldn\u{2019}t be copied" } else { "Some of it couldn\u{2019}t be downloaded" }, &Outcome { failed, ..Default::default() });
                if let Some(f) = then.filter(|_| !made.is_empty()) {
                    f(app, made, whole);
                }
            });
        });
    }

    /// Opens files from inside an archive or account. They go to a temporary folder, marked as
    /// read-only, so nobody edits a copy believing it to be the real thing.
    pub fn open_inner(&mut self, inner: Inner) {
        let key = match &inner {
            Inner::Zip { file, inner } => format!("{}|{:?}|{}", file.display(), self.archives.iter().find(|a| a.file == *file).map(|a| a.modified), inner.join("|")),
            Inner::Cloud { account, items } => items.iter().fold(account.clone(), |s, i| format!("{s}|{}|{}", i.id, i.modified)),
        };
        enum Copies {
            Ready(Vec<PathBuf>),
            Needed(PathBuf),
        }
        let cached = self.opened.get(&key).cloned();
        let id = self.id();
        self.work.run(move || {
            if let Some(there) = cached.filter(|v| v.iter().all(|p| p.exists())) {
                return Ok(Copies::Ready(there));
            }
            let dir = open_dir().join(id.to_string());
            std::fs::create_dir_all(&dir).map(|_| Copies::Needed(dir))
        }, move |app, result| {
            let dir = match result {
                Ok(Copies::Ready(there)) => return app.open_copies(there),
                Ok(Copies::Needed(dir)) => dir,
                Err(e) => return app.warn(fileops::Error::from(e).to_string()),
            };
            let into = dir.clone();
            let then: Then = Rc::new(move |app, made, _| {
                let (into, key) = (into.clone(), key.clone());
                app.work.run(move || seal(&into), move |app, ()| {
                    app.opened.insert(key, made.clone());
                    app.open_copies(made);
                });
            });
            app.fetch(inner, dir, then);
        });
    }

    fn open_copies(&mut self, paths: Vec<PathBuf>) {
        let one = paths.len() == 1;
        let mut plain = Vec::new();
        for path in paths {
            if self.opener(&path) == super::openers::By::Sift {
                let place = Place::Archive { file: path, inner: String::new() };
                if one { return self.go(place); }
                self.add_tab(vec![place], false);
            } else {
                plain.push(path);
            }
        }
        self.open_paths(plain);
    }

    // Into an archive or account

    pub fn add_to_zip(&mut self, file: PathBuf, folder: String, paths: Vec<PathBuf>) {
        if let Some(reason) = self.archive_limit(&file) {
            return self.warn(reason);
        }
        let folder = super::place::archive_parts(&folder).0.to_owned();
        let what = format!("adding {} to {}", things(&paths), name_of(&file));
        self.start(super::ops::capital(&what), glyph::ZIP, Ask::AddToZip { archive: file.clone(), folder, from: paths }, move |app, o| {
            app.say_failures("That couldn\u{2019}t be added", &o);
            app.say_links(&o);
            let new: Vec<String> = o.done.into_iter().map(|d| d.1.to_string_lossy().into_owned()).collect();
            if !app.zip_changed(&file, &new) && !new.is_empty() {
                app.toast(glyph::ZIP, format!("Added to {}", name_of(&file)));
            }
            app.did(what, Change::Added(file, new));
        });
    }

    /// Reads an archive again wherever it is open, and selects what is new there. Answers whether it
    /// is open at all.
    fn zip_changed(&mut self, file: &Path, new: &[String]) -> bool {
        self.archives.retain(|a| a.file != file);
        let mut ids = Vec::new();
        for p in self.tabs.iter_mut().flat_map(super::Tab::lists_mut) {
            let Place::Archive { inner, .. } = &p.place else { continue };
            if !p.place.is_in_archive(file) {
                continue;
            }
            let name = |path: &String| {
                if p.place.archive_results() {
                    return Some(Place::path_in(file, path).into_os_string());
                }
                let rest = if inner.is_empty() { path } else { path.strip_prefix(inner.as_str())?.strip_prefix('/')? };
                rest.split('/').next().map(Into::into)
            };
            let want: Vec<_> = new.iter().filter_map(name).collect();
            if !want.is_empty() {
                p.want = want;
            }
            ids.push(p.id);
        }
        ids.iter().for_each(|id| self.reload(*id));
        !ids.is_empty()
    }

    /// Changes something in a ZIP file. `new` is what to select afterwards, and `then` only comes
    /// when it worked.
    pub fn change_zip(&mut self, title: String, file: PathBuf, change: archive::Change, new: Vec<String>, then: impl FnOnce(&mut App) + 'static) {
        self.start(title, glyph::ZIP, Ask::ChangeZip { archive: file.clone(), change: change.clone() }, move |app, o| {
            let fine = o.failed.is_empty() && !o.stopped;
            app.say_failures("This archive couldn\u{2019}t be changed", &o);
            if let (true, archive::Change::Rename(names)) = (fine, &change) {
                app.follow_inside(&file, names);
            }
            app.zip_changed(&file, if fine { &new } else { &[] });
            app.look_again();
            if fine {
                then(app);
            }
        });
    }

    /// Lists that show a folder of an archive go on doing that when it gets another name.
    fn follow_inside(&mut self, file: &Path, names: &[(String, String)]) {
        for p in self.tabs.iter_mut().flat_map(super::Tab::lists_mut).filter(|p| p.place.is_in_archive(file)) {
            let Place::Archive { inner, .. } = &mut p.place else { continue };
            let (folder, search) = super::place::archive_parts(inner);
            let below = |(a, b): &(String, String)| folder.strip_prefix(a.as_str()).filter(|r| r.is_empty() || r.starts_with('/')).map(|r| (a.len(), format!("{b}{r}")));
            let new = names.iter().filter_map(below).max_by_key(|n| n.0).map(|n| n.1);
            if let Some(new) = new {
                *inner = search.map_or_else(|| new.clone(), |q| format!("{new}{FIND}{q}"));
            }
        }
    }

    /// Copies files from this PC to the open folder of an account.
    pub fn upload(&mut self, paths: Vec<PathBuf>) {
        if let Place::Cloud { account, trail } = self.here().place.clone() {
            self.upload_to(account, trail.last().map(|s| s.id.clone()).unwrap_or_default(), paths);
        }
    }
    pub fn upload_to(&mut self, account: String, folder: String, paths: Vec<PathBuf>) {
        let cancel = Cancel::new();
        let phone = account.starts_with(PHONE);
        let (verb, icon) = if phone { ("Copying", glyph::COPY) } else { ("Uploading", glyph::CLOUD) };
        let title = format!("{verb} {} to {}", things(&paths), self.names().account(&account));
        let id = self.own_job(title, icon, cancel.clone());
        let source = self.source(&account);
        self.work.slow(move |tx| {
            let (mut total, mut count) = (0, 0);
            paths.iter().for_each(|p| measure(p, &mut total, &mut count));
            let mut t = Trip::new(tx.clone(), id, cancel, total, count);
            let mut names = Vec::new();
            match source.open(&tx) {
                Ok(p) => names.extend(paths.iter().filter_map(|f| t.up(&*p, f, &folder))),
                Err(e) => t.fail(PathBuf::new(), e),
            }
            let failed = t.failed;
            tx.send(move |app| {
                app.end_job(id);
                app.say_failures(if phone { "Some files couldn\u{2019}t be copied" } else { "Some files couldn\u{2019}t be uploaded" }, &Outcome { failed, ..Default::default() });
                app.account_changed(&account);
                let there = |p: &Pane| matches!(&p.place, Place::Cloud { account: a, trail } if *a == account && trail.last().map_or("", |s| s.id.as_str()) == folder);
                let mut open = false;
                for p in app.tabs.iter_mut().flat_map(|t| &mut t.panes).filter(|p| there(p)) {
                    p.want = names.iter().map(Into::into).collect();
                    open = true;
                }
                if !open && !names.is_empty() {
                    app.toast(icon, format!("{} {}", if phone { "Copied" } else { "Uploaded" }, fmt::plural(names.len() as u64, "item", "items")));
                }
            });
        });
    }

    pub fn delete_remote(&mut self) {
        let p = self.here();
        let can = p.caps.delete;
        let (account, items) = match Inner::of(p) {
            Some(Inner::Cloud { account, items }) => (account, items),
            Some(Inner::Zip { .. }) if !can => return self.warn("Things can only be taken out of ZIP files. Extract this archive, and compress it again without them."),
            Some(Inner::Zip { file, inner }) => {
                let what = Inner::Zip { file: file.clone(), inner: inner.clone() }.what();
                let (title, name) = (format!("Delete {what} from the archive?"), name_of(&file));
                let text = format!("This changes \u{201c}{name}\u{201d}, and there is no way back. The Recycle Bin can\u{2019}t hold parts of an archive.");
                return self.confirm(&title, &text, "Delete for good", move |app| {
                    app.change_zip(format!("Deleting {what} from {name}"), file.clone(), archive::Change::Remove(inner.clone()), Vec::new(), |_| {});
                });
            }
            None => return,
        };
        if !can {
            return self.warn(if p.place.on_phone() { "This device doesn\u{2019}t let anything be deleted from here." } else { "This account can only be read. You can allow changes in Settings." });
        }
        let what = Inner::Cloud { account: account.clone(), items: items.clone() }.what();
        let name = self.names().account(&account);
        let (text, yes) = if p.caps.for_good {
            (format!("There is no trash on {name}, so there is no way back."), "Delete for good")
        } else {
            (format!("It goes to the trash of {name}, and can be brought back from there on the web."), "Delete")
        };
        self.confirm(&format!("Delete {what}?"), &text, yes, move |app| app.erase_remote(account.clone(), items.clone()));
    }

    /// Deletes things in an account, without a question.
    fn erase_remote(&mut self, account: String, items: Vec<Item>) {
        let what = Inner::Cloud { account: account.clone(), items: items.clone() }.what();
        let cancel = Cancel::new();
        let job = self.own_job(format!("Deleting {what}"), glyph::DELETE, cancel.clone());
        let source = self.source(&account);
        self.work.slow(move |tx| {
            let mut o = Outcome::default();
            let mut miss = |name: &str, e: connect::Error| {
                if e != connect::Error::Cancelled {
                    o.failed.push(Failure { path: name.into(), text: e.to_string(), denied: false });
                }
            };
            match source.open(&tx) {
                Err(e) => miss("", e),
                Ok(p) => {
                    for (n, i) in items.iter().enumerate() {
                        let (at, name) = (Progress { files: n as u64, total_files: items.len() as u64, bytes: 0, total_bytes: 0, counting: false }, i.name.clone());
                        tx.send(move |app| app.job_progress(job, at, name));
                        if let Err(e) = p.delete(i, &cancel) {
                            // Without a connection the others have no chance either.
                            let over = matches!(e, connect::Error::Cancelled | connect::Error::Offline(_) | connect::Error::Auth(_));
                            miss(&i.name, e);
                            if over {
                                break;
                            }
                        }
                    }
                }
            }
            tx.send(move |app| {
                app.end_job(job);
                app.say_failures("Some of it couldn\u{2019}t be deleted", &o);
                app.account_changed(&account);
            });
        });
    }

    pub fn make_remote_folder(&mut self) {
        let (account, trail) = match self.here().place.clone() {
            Place::Cloud { account, trail } => (account, trail),
            Place::Archive { file, inner } => {
                let inner = super::place::archive_parts(&inner).0.to_owned();
                return self.prompt("New folder", glyph::NEW_FOLDER, "Name", "New folder", "Create", move |app, name| {
                    let path = if inner.is_empty() { name } else { format!("{inner}/{name}") };
                    let (zip, new) = (file.clone(), vec![path.clone()]);
                    let title = format!("Creating a folder in {}", name_of(&file));
                    app.change_zip(title, file.clone(), archive::Change::NewFolder(path), new.clone(), move |app| app.did("creating a folder", Change::Added(zip, new)));
                });
            }
            _ => return,
        };
        let folder = trail.last().map(|s| s.id.clone()).unwrap_or_default();
        let pane = self.here().id;
        let place = self.here().place.clone();
        self.prompt("New folder", glyph::NEW_FOLDER, "Name", "New folder", "Create", move |app, name| {
            let (id, folder, place) = (account.clone(), folder.clone(), place.clone());
            app.on_account(
                &account,
                move |p| p.make_dir(&folder, &name, &Cancel::new()),
                move |app, r| match r {
                    Ok(item) => {
                        app.account_changed(&id);
                        if let Some(p) = app.pane_by_id(pane).filter(|p| p.place == place) {
                            p.want = vec![item.name.into()];
                        }
                    }
                    Err(e) => app.warn(e.to_string()),
                },
            );
        });
    }

    pub fn rename_remote(&mut self, pane: u32, row: usize, new: String) {
        let Some(p) = self.pane_by_id(pane) else { return };
        if let Place::Archive { file, .. } = p.place.clone() {
            let Some(inner) = archive_path(&file, &p.list.dirs[p.list.entries[row].dir as usize]) else { return };
            let name = p.list.name(row).into_owned();
            self.rename_row(pane, row, &new);
            return self.rename_inside(file, &inner, vec![(name, new)]);
        }
        let (Place::Cloud { account, .. }, Some(item)) = (p.place.clone(), p.list.remote.get(row).cloned()) else { return };
        let place = p.place.clone();
        // It shows at once, and the list is read again when it is done.
        self.rename_row(pane, row, &new);
        let id = account.clone();
        self.on_account(
            &account,
            move |p| p.rename(&item, &new, &Cancel::new()),
            move |app, r| {
                match r {
                    Ok(item) => {
                        if let Some(p) = app.pane_by_id(pane).filter(|p| p.place == place) {
                            p.want = vec![item.name.into()];
                        }
                    }
                    Err(e) => app.warn(e.to_string()),
                }
                app.account_changed(&id);
                app.look_again();
            },
        );
    }

    /// Gives things in a folder of a ZIP file other names, all at once.
    pub fn rename_inside(&mut self, file: PathBuf, inner: &str, names: Vec<(String, String)>) {
        let path = |name: &str| if inner.is_empty() { name.to_string() } else { format!("{inner}/{name}") };
        let what = format!("renaming {}", things(&names.iter().map(|n| PathBuf::from(&n.0)).collect::<Vec<_>>()));
        let pairs: Vec<(String, String)> = names.iter().map(|(a, b)| (path(a), path(b))).collect();
        let new = pairs.iter().map(|p| p.1.clone()).collect();
        self.change_zip(super::ops::capital(&what), file.clone(), archive::Change::Rename(pairs.clone()), new, move |app| app.did(what, Change::Inside(file, pairs)));
    }

    /// Asks a service to search everything it holds.
    pub fn search_account(&mut self, text: String) {
        let Place::Cloud { account, mut trail } = self.here().place.clone() else { return };
        trail.retain(|s| !s.id.starts_with(FIND));
        trail.push(Step { id: format!("{FIND}{text}"), name: format!("\u{201c}{text}\u{201d}") });
        self.go(Place::Cloud { account, trail });
    }
}

/// Moves files between this PC and an account, and says how far along it is.
struct Trip {
    tx: Tx,
    id: u32,
    cancel: Cancel,
    /// Bytes of the files that are done.
    base: u64,
    total: u64,
    files: u64,
    count: u64,
    last: Instant,
    failed: Vec<Failure>,
    /// Marks what comes down as coming from strangers.
    web: bool,
    /// The folders it is in right now, the outer ones first.
    inside: Vec<String>,
}

impl Trip {
    fn new(tx: Tx, id: u32, cancel: Cancel, total: u64, count: u64) -> Self {
        Self { tx, id, cancel, base: 0, total, files: 0, count, last: Instant::now(), failed: Vec::new(), web: false, inside: Vec::new() }
    }

    fn fail(&mut self, path: PathBuf, e: connect::Error) {
        if e != connect::Error::Cancelled {
            self.failed.push(Failure { path, text: e.to_string(), denied: false });
        }
    }

    /// Runs one transfer and passes on its progress.
    fn run<T>(&mut self, name: &str, size: Option<u64>, f: impl FnOnce(&Cancel, connect::Progress) -> connect::Result<T>) -> connect::Result<T> {
        self.cancel.check()?;
        let (tx, id, cancel) = (self.tx.clone(), self.id, self.cancel.clone());
        let p = Progress { bytes: self.base, total_bytes: self.total, files: self.files, total_files: self.count, counting: false };
        let mut last = self.last;
        let mut seen = 0;
        let r = f(&cancel, &mut |n, _| {
            seen = n;
            if last.elapsed() > Duration::from_millis(80) {
                last = Instant::now();
                let bytes = p.bytes.saturating_add(n);
                let (p, name) = (Progress { bytes, total_bytes: p.total_bytes.max(bytes), ..p }, name.to_string());
                tx.send(move |app| app.job_progress(id, p, name));
            }
        });
        self.last = last;
        self.base = self.base.saturating_add(size.unwrap_or(seen));
        self.files += 1;
        r
    }

    /// Returns where it went.
    fn down(&mut self, p: &dyn Provider, item: &Item, dir: &Path) -> Option<PathBuf> {
        // Repositories are listed as "owner/name".
        let name = connect::safe_file_name(item.name.rsplit('/').next().unwrap_or(&item.name));
        let path = fileops::free_name(&dir.join(name));
        if !item.is_dir {
            return match self.run(&item.name, item.size, |c, step| p.download(item, &path, c, step)) {
                Ok(()) => {
                    if self.web {
                        let _ = std::fs::write(format!("{}:Zone.Identifier", path.display()), "[ZoneTransfer]\r\nZoneId=3\r\n");
                    }
                    Some(path)
                }
                Err(e) => {
                    self.fail(item.name.clone().into(), e);
                    None
                }
            };
        }
        // A shortcut can lead back to a folder that it is in, and then this would never end.
        let folder = connect::folder_of(&item.id).to_string();
        if self.inside.contains(&folder) {
            self.failed.push(Failure { path: item.name.clone().into(), text: "This shortcut leads back to a folder that it is in, so it was left out.".into(), denied: false });
            return None;
        }
        let mut below = Vec::new();
        let listed = p.list(&item.id, &self.cancel, &mut |b| below.extend(b));
        if let Err(e) = listed {
            self.fail(item.name.clone().into(), e);
            return None;
        }
        if let Err(e) = std::fs::create_dir(&path) {
            self.failed.push(Failure { path, text: fileops::Error::from(e).to_string(), denied: false });
            return None;
        }
        self.total = below.iter().filter_map(|i| i.size).fold(self.total, u64::saturating_add);
        self.count += below.len() as u64;
        self.inside.push(folder);
        for i in &below {
            if self.cancel.is_cancelled() {
                break;
            }
            self.down(p, i, &path);
        }
        self.inside.pop();
        Some(path)
    }

    /// Returns the name it got.
    fn up(&mut self, p: &dyn Provider, path: &Path, folder: &str) -> Option<String> {
        let name = name_of(path);
        let mut miss = |text: String| self.failed.push(Failure { path: path.into(), text, denied: false });
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => {
                miss(fileops::Error::from(e).to_string());
                return None;
            }
        };
        // It can lead anywhere, also back to where it is.
        if meta.file_type().is_symlink() {
            miss("This leads to another place, so it was left out.".into());
            return None;
        }
        let r = if meta.is_dir() {
            // Better no folder than an empty one that looks as if everything was there.
            let inside = match std::fs::read_dir(path) {
                Ok(d) => d,
                Err(e) => {
                    miss(fileops::Error::from(e).to_string());
                    return None;
                }
            };
            p.make_dir(folder, &name, &self.cancel.clone()).inspect(|made| {
                for e in inside {
                    if self.cancel.is_cancelled() {
                        break;
                    }
                    match e {
                        Ok(e) => {
                            self.up(p, &e.path(), &made.id);
                        }
                        Err(e) => self.failed.push(Failure { path: path.into(), text: fileops::Error::from(e).to_string(), denied: false }),
                    }
                }
            })
        } else {
            self.run(&name, Some(meta.len()), |c, step| p.upload(folder, path, c, step))
        };
        match r {
            Ok(i) => Some(i.name),
            Err(e) => {
                self.fail(path.into(), e);
                None
            }
        }
    }
}

fn measure(p: &Path, bytes: &mut u64, files: &mut u64) {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() => {}
        Ok(m) if m.is_dir() => std::fs::read_dir(p).into_iter().flatten().flatten().for_each(|e| measure(&e.path(), bytes, files)),
        Ok(m) => {
            *bytes += m.len();
            *files += 1;
        }
        Err(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, size: u64) -> archive::Entry {
        archive::Entry { path: path.into(), is_dir: size == 0, size, ..Default::default() }
    }

    /// A folder that stands for a phone, with the camera's folder open.
    fn phone(name: &str) -> (super::super::stage::Stage, String) {
        const DCIM: &str = "Internal storage/DCIM";
        let files = ["a", "b", "c", "d", "e"].map(|n| format!("{DCIM}/{n}.jpg"));
        let mut all: Vec<&str> = files.iter().map(String::as_str).collect();
        all.push("Internal storage/Documents/list.txt");
        let mut s = super::super::stage::Stage::new(name, &all);
        // What is really connected is found out in the background, and must not come later.
        s.settle();
        // The later in the alphabet, the older.
        for (n, f) in files.iter().enumerate() {
            let t = std::time::SystemTime::now() - Duration::from_secs(3600 * (n as u64 + 1));
            std::fs::File::options().write(true).open(s.1.join(f)).unwrap().set_modified(t).unwrap();
        }
        let id = format!("{}{}", connect::phone::PRETEND, s.1.display());
        s.0.world.phones = vec![Phone { id: id.clone(), name: "Pixel 9".into() }];
        s.0.side.stale = true;
        let step = |id: &str, name: &str| Step { id: id.into(), name: name.into() };
        s.0.go(Place::Cloud { account: format!("{PHONE}{id}"), trail: vec![step("Internal storage", "Internal storage"), step(DCIM, "DCIM")] });
        s.settle();
        (s, id)
    }

    #[test]
    fn photos_on_a_phone() {
        let (mut s, id) = phone("phone-photos");
        assert!(s.0.side.rows.iter().any(|r| r.title == "Pixel 9" && r.glyph == glyph::PHONE));
        let p = s.0.here();
        assert_eq!((p.view.mode, p.caps.for_good), (crate::config::Mode::Grid, true));
        assert_eq!((0..p.len()).map(|i| p.list.name(p.row(i)).into_owned()).collect::<Vec<_>>(), ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]);

        // Copied to this PC, they aren't from strangers.
        let (from, to) = (s.0.here().place.clone(), s.1.join("Internal storage/Documents"));
        s.0.here_mut().pick_only(1);
        s.0.bring_out(Inner::of(s.0.here()).unwrap(), to.clone(), false);
        s.until(|a| a.jobs.is_empty() && to.join("b.jpg").exists());
        assert!(!std::path::PathBuf::from(format!("{}:Zone.Identifier", to.join("b.jpg").display())).exists());
        assert!(s.1.join("Internal storage/DCIM/b.jpg").exists());

        // It is gone at once, so there is a question first.
        s.0.here_mut().pick_only(0);
        s.0.run(crate::cmd::Cmd::Delete);
        s.dialog("Delete \u{201c}a.jpg\u{201d}?");
        s.0.accept_dialog();
        s.until(|a| a.here().len() == 4 && a.jobs.is_empty());
        assert!(!s.1.join("Internal storage/DCIM/a.jpg").exists());

        // Without the cable nothing of it is left, and it comes back together with it.
        let all = std::mem::take(&mut s.0.world.phones);
        s.0.phones_changed(&all);
        assert!(s.0.clouds.is_empty() && s.0.here().stale.is_some());
        std::fs::rename(s.1.join("Internal storage"), s.1.join("away")).unwrap();
        s.until(|a| matches!(a.here().state, super::super::pane::State::Failed { .. }));
        assert_eq!(s.0.names().title(&Place::phone(&id)), "Phone or camera");
        std::fs::rename(s.1.join("away"), s.1.join("Internal storage")).unwrap();
        s.0.world.phones = all;
        s.0.phones_changed(&[]);
        s.until(|a| a.here().len() == 4);
        assert!(s.0.here().place == from);
    }

    #[test]
    fn photos_can_be_moved_off_a_phone() {
        let (mut s, _) = phone("phone-move");
        let (there, to) = (s.1.join("Internal storage/DCIM"), s.1.join("Internal storage/Documents"));
        s.0.here_mut().pick_only(0);
        s.keys("Ctrl+Right Ctrl+Space Ctrl+X");
        assert!(s.0.toasts.last().unwrap().text().starts_with("Cut 2 items"));
        s.0.paste_into(to.clone());
        s.until(|a| a.here().len() == 3 && a.jobs.is_empty());
        assert!(to.join("a.jpg").exists() && to.join("b.jpg").exists() && !there.join("a.jpg").exists() && !there.join("b.jpg").exists());
        assert!(s.0.inner_clip.is_none(), "they can't be moved twice");

        // When something doesn't arrive, everything stays where it is.
        s.0.here_mut().pick_only(0);
        s.keys("Shift+Right");
        let two = Inner::of(s.0.here()).unwrap();
        std::fs::remove_file(there.join("d.jpg")).unwrap();
        s.0.bring_out(two, to.clone(), true);
        s.until(|a| a.jobs.is_empty() && a.toasts.iter().any(|t| t.text().contains("nothing was deleted")));
        assert!(to.join("c.jpg").exists() && there.join("c.jpg").exists());
    }

    #[test]
    fn unlocking_a_phone_is_enough() {
        let (mut s, _) = phone("phone-locked");
        let lock = s.1.join(".locked");
        std::fs::write(&lock, "").unwrap();
        s.0.account_changed(&format!("{PHONE}{}{}", connect::phone::PRETEND, s.1.display()));
        let failed = |a: &App| matches!(&a.here().state, super::super::pane::State::Failed { title, .. } if title == "The device isn\u{2019}t ready");
        s.until(failed);
        // It tries again by itself, and says nothing about that.
        for _ in 0..200 {
            s.frame();
            assert!(failed(&s.0));
        }
        std::fs::remove_file(&lock).unwrap();
        s.until(|a| a.here().len() == 5);
        assert_eq!(s.0.here().view.mode, crate::config::Mode::Grid);
    }

    #[test]
    fn large_transfer_progress() {
        let tx = crate::app::work::Work::new(|| {}).tx;
        let mut trip = Trip { base: u64::MAX - 1, last: Instant::now() - Duration::from_secs(1), ..Trip::new(tx, 0, Cancel::new(), u64::MAX, 2) };
        trip.run("file", Some(10), |_, step| {
            step(10, Some(10));
            Ok(())
        }).unwrap();
        assert_eq!(trip.base, u64::MAX);
    }
    #[test]
    fn shortcuts_that_lead_back() {
        struct Drive;
        impl Provider for Drive {
            fn caps(&self) -> Caps { Caps::default() }
            fn list(&self, id: &str, _: &Cancel, sink: connect::Sink) -> connect::Result<()> {
                let dir = |id: &str, name: &str| Item { id: id.into(), name: name.into(), is_dir: true, ..Default::default() };
                let file = Item { id: "f".into(), name: "f".into(), ..Default::default() };
                sink(match id {
                    "a" => vec![file, dir("b", "Inner")],
                    _ => vec![file, dir("shortcut:s:a", "Back"), dir("c", "Other")],
                });
                Ok(())
            }
            fn download(&self, _: &Item, to: &Path, _: &Cancel, _: connect::Progress) -> connect::Result<()> {
                std::fs::write(to, "x").unwrap();
                Ok(())
            }
        }
        // "Other" has the same things in it again, so it ends there too.
        let s = super::super::stage::Stage::new("shortcut-back", &[]);
        let mut trip = Trip::new(crate::app::work::Work::new(|| {}).tx, 0, Cancel::new(), 0, 1);
        let top = Item { id: "a".into(), name: "Top".into(), is_dir: true, ..Default::default() };
        assert_eq!(trip.down(&Drive, &top, &s.1), Some(s.1.join("Top")));
        assert_eq!(s.on_disk(), ["Top\\Inner\\Other\\f = x", "Top\\Inner\\f = x", "Top\\f = x"]);
        assert_eq!(trip.failed.len(), 3);
        assert!(trip.failed[0].text.contains("leads back"));
        assert!(trip.inside.is_empty());
    }
    #[test]
    fn oversized_folder() {
        let all = [entry("a", 0), entry("a/x", u64::MAX - 1), entry("a/y", 9)];
        let l = rows(&all, Path::new("sample.zip"), "");
        assert_eq!(l.entries[0].known_size(), None);
    }

    #[test]
    fn late_connection_after_disconnect() {
        let mut s = super::super::stage::Stage::new("late-connection", &[]);
        s.settle();
        s.0.cfg.accounts.push(Account {
            id: "test".into(), service: Service::GitHub, host: "git".into(), label: "test".into(),
            name: String::new(), client_id: String::new(), write: false,
        });
        // Opening this provider does no work until it is asked for a list.
        let source = s.0.source("test");
        s.0.cfg.accounts.clear();
        source.open(&s.0.work.tx).unwrap();
        s.0.work.wait(Duration::from_secs(5)).unwrap()(&mut s.0);
        assert!(!s.0.clouds.contains_key("test"));
    }

    #[test]
    fn late_rename() {
        struct Drive;
        impl Provider for Drive {
            fn caps(&self) -> Caps { Caps::default() }
            fn list(&self, _: &str, _: &Cancel, _: connect::Sink) -> connect::Result<()> { Ok(()) }
            fn download(&self, _: &Item, _: &Path, _: &Cancel, _: connect::Progress) -> connect::Result<()> { Err(connect::Error::Unsupported) }
            fn rename(&self, item: &Item, name: &str, _: &Cancel) -> connect::Result<Item> {
                Ok(Item { name: name.into(), ..item.clone() })
            }
        }
        let mut s = super::super::stage::Stage::new("remote-rename", &[]);
        s.settle();
        s.0.clouds.insert("test".into(), Arc::new(Drive));
        let p = s.0.here_mut();
        let pane = p.id;
        p.place = Place::Cloud { account: "test".into(), trail: Vec::new() };
        p.list = listing(&[Item { name: "old".into(), ..Default::default() }]);
        s.0.rename_remote(pane, 0, "new".into());
        s.0.here_mut().place = Place::Folder(s.1.clone());
        s.0.here_mut().want = vec!["mine".into()];
        s.0.work.wait(Duration::from_secs(5)).unwrap()(&mut s.0);
        assert_eq!(s.0.here().want, [std::ffi::OsString::from("mine")]);
    }

    use crate::app::stage::Stage;
    use crate::cmd::{Cmd, Key};

    fn pack(s: &Stage, name: &str, from: &str, pass: Option<&str>) -> PathBuf {
        let file = s.1.join(name);
        let ctl = archive::Control { cancel: &Default::default(), progress: &|_, _, _| {} };
        archive::create(&file, &[s.1.join(from)], archive::Format::Zip, archive::Level::Normal, pass, &ctl).unwrap();
        file
    }

    fn find(s: &mut Stage, text: &str) {
        s.0.run(Cmd::FindHere);
        text.chars().for_each(|c| s.0.typed(c));
        s.0.filter_enter(Key::parse("Ctrl+Enter").unwrap());
        s.settle();
        assert!(s.0.here().place.archive_results());
    }

    #[test]
    fn archive_search_scope_and_limit() {
        let all = [entry("a/b/x.pdf", 4000), entry("a/b/y.pdf", 4000), entry("ab/x.pdf", 5000), entry("a/x.pdf", 1), entry("a/b", 0)];
        let hits = |text, cap| archive_hits(&all, Path::new("test.zip"), "a", &crate::app::parse_query(text), cap);
        assert_eq!(hits("*.pdf -y size:>1kb", 10).path(0), PathBuf::from("test.zip\\a\\b\\x.pdf"));
        assert_eq!(hits("ext:pdf", 10).len(), 3);
        assert_eq!(hits("*.pdf", 2).len(), 2);
        assert_eq!(hits("b", 10).entries[0].size, 8000);
        let p = Place::Archive { file: "test.zip".into(), inner: format!("a/b{FIND}a/b|%") };
        assert_eq!(Place::parse(&p.to_text()), Some(p.clone()));
        assert_eq!(p.trail().last(), Some(&p));
        assert_eq!(p.parent(), Some(Place::Archive { file: "test.zip".into(), inner: "a/b".into() }));
    }

    #[test]
    fn archive_result_actions() {
        let mut s = Stage::new("archive-results", &["Set\\one\\same.txt", "Set\\two\\same.txt", "Set\\top.txt", "extra.txt"]);
        let zip = pack(&s, "test.zip", "Set", None);
        let base = Place::Archive { file: zip.clone(), inner: "Set".into() };
        s.0.go(base.clone());
        s.settle();
        assert!(s.0.here().caps.search);
        find(&mut s, "*.txt");
        assert_eq!(s.0.here().len(), 3);
        let pos = (0..3).find(|&i| s.0.here().path(i) == zip.join("Set\\two\\same.txt")).unwrap();
        s.0.here_mut().pick_only(pos);
        let Some(Inner::Zip { inner, .. }) = Inner::of(s.0.here()) else { panic!() };
        assert_eq!(inner, ["Set/two/same.txt"]);
        s.0.run(Cmd::Extract);
        s.settle();
        assert_eq!(std::fs::read_to_string(s.1.join("same.txt")).unwrap(), "Set\\two\\same.txt");
        s.0.run(Cmd::Rename);
        "different".chars().for_each(|c| s.0.typed(c));
        s.0.finish_rename(true);
        s.settle();
        assert_eq!(s.0.here().chosen_paths(), [zip.join("Set\\two\\different.txt")]);
        s.0.undo();
        s.settle();
        assert_eq!(s.0.here().chosen_paths(), [zip.join("Set\\two\\same.txt")]);
        let ctl = archive::Control { cancel: &Default::default(), progress: &|_, _, _| {} };
        archive::add_to_zip(&zip, "Set", &[s.1.join("extra.txt")], archive::Conflict::KeepBoth, &ctl).unwrap();
        s.until(|a| a.here().len() == 4);
        s.0.run(Cmd::Up);
        s.settle();
        assert_eq!(s.0.here().place, base);
        find(&mut s, "two");
        s.0.here_mut().pick_only(0);
        s.0.run(Cmd::Open);
        s.settle();
        assert_eq!(s.0.here().place, Place::Archive { file: zip, inner: "Set/two".into() });
        s.0.run(Cmd::Back);
        s.settle();
        assert!(s.0.here().place.archive_results());
    }

    #[test]
    fn cut_out_of_a_zip() {
        let mut s = Stage::new("zip-cut", &["both/a.txt", "both/b.txt", "to/x.txt"]);
        let zip = pack(&s, "both.zip", "both", None);
        s.0.go(Place::Archive { file: zip.clone(), inner: String::new() });
        s.settle();
        s.0.go(Place::Archive { file: zip.clone(), inner: "both".into() });
        s.settle();
        assert_eq!(s.0.here().len(), 2);
        s.0.here_mut().pick_only(0);
        s.keys("Ctrl+X");
        s.0.paste_into(s.1.join("to"));
        s.until(|a| a.jobs.is_empty() && a.here().len() == 1);
        assert!(s.1.join("to/a.txt").exists());
        assert_eq!(s.0.here().path(0), zip.join("both\\b.txt"));
    }

    #[test]
    fn archive_batch_and_delete() {
        let mut s = Stage::new("archive-batch", &["Set\\one\\same.txt", "Set\\two\\same.txt"]);
        let file = pack(&s, "set.zip", "Set", None);
        s.0.go(Place::Archive { file: file.clone(), inner: String::new() });
        s.settle();
        find(&mut s, "ext:txt");
        s.0.here_mut().pick_all();
        s.0.run(Cmd::BulkRename);
        s.settle();
        s.write(super::super::renaming::FIND, "same");
        s.write(super::super::renaming::WITH, "new");
        s.settle();
        s.0.accept_dialog();
        s.settle();
        let mut got = s.0.here().chosen_paths();
        got.sort();
        assert_eq!(got, [file.join("Set\\one\\new.txt"), file.join("Set\\two\\new.txt")]);
        let keep = s.0.here().path(1);
        s.0.here_mut().pick_only(0);
        s.0.run(Cmd::Delete);
        s.0.accept_dialog();
        s.settle();
        assert_eq!(s.0.here().len(), 1);
        assert_eq!(s.0.here().path(0), keep);
    }

    #[test]
    fn a_folder_and_what_is_in_it_get_new_names() {
        let mut s = Stage::new("archive-nested-names", &["Set\\old\\old\\old.txt", "Set\\old\\keep.txt"]);
        let file = pack(&s, "set.zip", "Set", None);
        let files = |zip: &Path| {
            let ctl = archive::Control { cancel: &Default::default(), progress: &|_, _, _| {} };
            let mut all: Vec<String> = archive::list(zip, &ctl).unwrap().into_iter().filter(|e| !e.is_dir).map(|e| e.path).collect();
            all.sort();
            all
        };
        s.0.go(Place::Archive { file: file.clone(), inner: String::new() });
        s.settle();
        find(&mut s, "old");
        s.0.here_mut().pick_all();
        s.0.run(Cmd::BulkRename);
        s.settle();
        s.write(super::super::renaming::FIND, "old");
        s.write(super::super::renaming::WITH, "new");
        s.settle();
        s.0.accept_dialog();
        s.settle();
        assert_eq!(files(&file), ["Set/new/keep.txt", "Set/new/new/new.txt"]);
        s.0.undo();
        s.settle();
        assert_eq!(files(&file), ["Set/old/keep.txt", "Set/old/old/old.txt"]);
    }

    #[test]
    fn archive_password_before_dialog() {
        let mut s = Stage::new("archive-password", &["x.txt"]);
        let file = pack(&s, "protected.zip", "x.txt", Some("example"));
        s.0.go(Place::Archive { file, inner: String::new() });
        s.settle();
        s.0.here_mut().pick_only(0);
        for cmd in [Cmd::NewFolder, Cmd::Rename, Cmd::BulkRename, Cmd::Paste, Cmd::Delete] {
            assert_eq!(s.0.missing(cmd), Some(PASSWORD));
            s.0.run(cmd);
            assert!(s.0.dialogs.is_empty() && s.0.rename.is_none());
        }
    }

    #[test]
    fn nested_archive_and_back() {
        let mut s = Stage::new("archive-nested", &["inside.txt"]);
        pack(&s, "inner.zip", "inside.txt", None);
        let file = pack(&s, "outer.zip", "inner.zip", None);
        let outer = Place::Archive { file, inner: String::new() };
        s.0.go(outer.clone());
        s.settle();
        for leave in [Cmd::Back, Cmd::Up] {
            s.0.here_mut().pick_only(0);
            s.0.run(Cmd::Open);
            s.until(|a| a.here().list.find("inside.txt".as_ref()).is_some());
            assert!(matches!(&s.0.here().place, Place::Archive { file, .. } if file.starts_with(open_dir())));
            s.0.run(leave);
            s.settle();
            assert_eq!(s.0.here().place, outer);
        }
    }

    #[test]
    fn huge_archive() {
        let all = [entry("a", 0), entry("a/b", u64::MAX), entry("a/c", 1)];
        assert_ne!(rows(&all, Path::new("z.zip"), "").entries[0].size, 0);
    }

    #[test]
    fn cached_open() {
        let mut s = super::super::stage::Stage::new("cached-open", &["file"]);
        // Ask for confirmation so no application is launched.
        s.0.opened.insert("test|id|0".into(), vec![s.1.join("file"); 13]);
        let item = Item { id: "id".into(), ..Default::default() };
        s.0.open_inner(Inner::Cloud { account: "test".into(), items: vec![item] });
        assert!(s.0.dialogs.is_empty());
        s.until(|app| !app.dialogs.is_empty());
        assert!(s.0.dialogs[0].title.contains("13"));
    }

    #[test]
    fn folders_inside_an_archive() {
        let all = [entry("a", 0), entry("a/b", 0), entry("a/b/x.txt", 5), entry("a/y.txt", 7), entry("ab.txt", 3)];
        let names = |inner: &str| {
            let l = rows(&all, Path::new("C:\\z.zip"), inner);
            (0..l.len()).map(|i| format!("{} {}", l.name(i), l.entries[i].known_size().unwrap_or(0))).collect::<Vec<_>>()
        };
        assert_eq!(names(""), ["a 12", "ab.txt 3"]);
        assert_eq!(names("a"), ["b 5", "y.txt 7"]);
        assert_eq!(names("a/b"), ["x.txt 5"]);
        assert_eq!(rows(&all, Path::new("C:\\z.zip"), "a/b").path(0), PathBuf::from("C:\\z.zip\\a\\b\\x.txt"));
    }

    #[test]
    fn another_program_takes_things_out_of_an_archive() {
        let mut s = Stage::new("carry-out", &["Trip\\a.txt", "Trip\\Day 2\\b.txt"]);
        let zip = pack(&s, "x.zip", "Trip", None);
        let place = Place::Archive { file: zip, inner: "Trip".into() };
        s.0.go(place.clone());
        s.settle();
        s.keys("Ctrl+A");
        let carry = |s: &mut Stage| {
            let inner = Inner::of(s.0.here()).unwrap();
            s.0.carry(inner);
            match s.0.acts.pop() {
                Some(crate::app::Act::Carry(files)) => files,
                other => panic!("{other:?}"),
            }
        };
        let files = carry(&mut s);
        let names: Vec<_> = files.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["Day 2", "a.txt"]);
        // Only their names are known until somebody wants them.
        assert!(files.iter().all(|f| !f.exists()) && s.0.carried_so_far().is_none());
        s.0.fetch_carried();
        s.settle();
        let mut made = s.0.carried_so_far().unwrap().unwrap();
        made.sort();
        assert_eq!(made, files);
        assert_eq!(std::fs::read_to_string(files[0].join("b.txt")).unwrap(), "Trip\\Day 2\\b.txt");
        // Without a job there is no answer to wait for.
        s.pass(1.0);
        assert!(s.0.carried_so_far().is_none());
        s.pass(3.0);
        assert_eq!(s.0.carried_so_far(), Some(None));
        crate::app::copies::remove(files[0].parent().unwrap());
        s.0.drop_grab();
        assert!(s.0.carried.is_none() && s.0.here().place == place);
        // Let go in this window, they go straight to where they belong.
        let files = carry(&mut s);
        s.0.drag_dropped(crate::sys::data::Data::Files { paths: files.clone(), cut: false }, 5.0, 5.0, Default::default());
        s.settle();
        assert!(s.0.carried.is_none() && files.iter().all(|f| !f.exists()));
    }
}
