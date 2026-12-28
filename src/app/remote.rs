//! Things that aren't files on this PC: parts of archives, and items in connected accounts.
//! Nothing here is written to disk unless someone opens a file or copies it somewhere.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use connect::{Account, Cancel, Caps, Item, Provider, SecretStore, Service};
use fileops::Progress;
use gfx::FxMap;

use super::dialog::Dialog;
use super::jobs::{name_of, things};
use super::load::size_or_unknown;
use super::pane::Pane;
use super::place::{Place, Step, PUBLIC_GITHUB};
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
pub type Then = Rc<dyn Fn(&mut App, Vec<PathBuf>)>;

/// What is in an archive, kept while one of its folders is open.
#[derive(Clone)]
pub struct Catalog {
    pub file: PathBuf,
    pub size: u64,
    pub modified: i64,
    pub entries: Arc<[archive::Entry]>,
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
            Place::Archive { file, inner } => {
                let path = |&c: &usize| {
                    let name = p.list.name(p.row(c));
                    if inner.is_empty() { name.into_owned() } else { format!("{inner}/{name}") }
                };
                Some(Inner::Zip { file: file.clone(), inner: positions.iter().map(path).collect() })
            }
            Place::Cloud { account, .. } => Some(Inner::Cloud { account: account.clone(), items: positions.iter().filter_map(|&c| p.list.remote.get(p.row(c)).cloned()).collect() }),
            _ => None,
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

/// One folder of an archive as rows.
pub fn rows(entries: &[archive::Entry], file: &Path, inner: &str) -> Listing {
    let mut out = Listing::of(if inner.is_empty() { file.into() } else { file.join(inner.replace('/', "\\")) });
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
            *sizes.entry(top).or_default() += e.size;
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
        let p = match (&self.account, self.id.strip_prefix(PUBLIC_GITHUB)) {
            (Some(a), _) => connect::open(a, &secrets())?,
            (None, Some(owner)) => connect::github::public(owner),
            _ => return Err(connect::Error::Auth("This account isn't connected any more.".into())),
        };
        let (id, keep) = (self.id, p.clone());
        tx.send(move |app| {
            app.clouds.entry(id).or_insert(keep);
        });
        Ok(p)
    }
}

/// Where sign-ins are kept, encrypted for this Windows user.
pub fn secrets() -> SecretStore {
    SecretStore::new(Config::dir().join("accounts"))
}

/// Where files go that were opened from inside something. Each window has a folder of its own.
pub fn open_dir() -> PathBuf {
    std::env::temp_dir().join("Sift").join("open").join(std::process::id().to_string())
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
    fn account_changed(&mut self, account: &str) {
        let start = format!("{account}|");
        self.seen.retain(|s| !s.0.starts_with(&start));
        let now = self.ui.now;
        for p in self.tabs.iter_mut().flat_map(super::Tab::lists_mut) {
            if matches!(&p.place, Place::Cloud { account: a, .. } if a == account) {
                p.stale = Some(now);
            }
        }
    }

    /// Does something in an account on another thread.
    fn on_account<T: Send + 'static>(&mut self, account: &str, job: impl FnOnce(&dyn Provider) -> connect::Result<T> + Send + 'static, then: impl FnOnce(&mut App, connect::Result<T>) + Send + 'static) {
        let source = self.source(account);
        self.work.slow(move |tx| {
            let r = source.open(&tx).and_then(|p| job(&*p));
            tx.send(move |app| then(app, r));
        });
    }

    // Out of an archive or account

    /// Copies things from inside something into a folder.
    pub fn bring_out(&mut self, inner: Inner, to: PathBuf) {
        let (what, dest) = (format!("copying {}", inner.what()), to.clone());
        let then: Then = Rc::new(move |app, made| {
            app.want_paths(&made);
            app.touch(std::slice::from_ref(&dest));
            app.did(what.clone(), Change::New(made));
        });
        self.fetch(inner, to, then);
    }

    fn fetch(&mut self, inner: Inner, to: PathBuf, then: Then) {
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
            app.say_failures("Some files couldn't be extracted", &o);
            let made: Vec<PathBuf> = o.done.into_iter().map(|d| d.1).collect();
            if !made.is_empty() {
                then(app, made);
            }
        });
    }

    /// Asks for an archive's password and remembers it until the window closes.
    pub fn ask_password(&mut self, file: &Path, wrong: bool, then: impl Fn(&mut App) + 'static) {
        let key = file.to_path_buf();
        self.passwords.remove(file);
        let note = if wrong { "That password didn't work. Check the capital letters and try again." } else { "What is in this archive is encrypted." };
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
        let id = self.own_job(format!("Downloading {what}"), glyph::DOWNLOAD, cancel.clone());
        // The rest happens on this thread again, when the files are here.
        self.after.insert(id, then);
        // Windows treats files from strangers with more care once they are marked.
        let service = self.cfg.accounts.iter().find(|a| a.id == account).map(|a| a.service);
        let web = service.is_none_or(|s| s.is_mail() || s == Service::GitHub);
        let source = self.source(&account);
        self.work.slow(move |tx| {
            let mut t = Trip { tx: tx.clone(), id, cancel, base: 0, total: items.iter().filter_map(|i| i.size).sum(), files: 0, count: items.len() as u64, last: Instant::now(), failed: Vec::new(), web };
            let made: Vec<PathBuf> = match source.open(&tx) {
                Ok(p) => items.iter().filter_map(|i| t.down(&*p, i, &to)).collect(),
                Err(e) => {
                    t.fail(PathBuf::new(), e);
                    Vec::new()
                }
            };
            let failed = t.failed;
            tx.send(move |app| {
                app.end_job(id);
                let then = app.after.remove(&id);
                app.say_failures("Some of it couldn't be downloaded", &Outcome { failed, ..Default::default() });
                if let Some(f) = then.filter(|_| !made.is_empty()) {
                    f(app, made);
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
        if let Some(there) = self.opened.get(&key).filter(|v| v.iter().all(|p| p.exists())).cloned() {
            return self.open_paths(there);
        }
        // Each time a folder of its own, for files that have the same name.
        let dir = open_dir().join(self.id().to_string());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return self.warn(fileops::Error::from(e).to_string());
        }
        let then: Then = Rc::new(move |app, made| {
            for p in &made {
                if let Ok(mut m) = std::fs::metadata(p).map(|m| m.permissions()) {
                    m.set_readonly(true);
                    let _ = std::fs::set_permissions(p, m);
                }
            }
            app.opened.insert(key.clone(), made.clone());
            app.open_paths(made);
        });
        self.fetch(inner, dir, then);
    }

    // Into an archive or account

    pub fn add_to_zip(&mut self, file: PathBuf, folder: String, paths: Vec<PathBuf>) {
        if !file.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
            return self.warn("Files can only be added to ZIP archives.");
        }
        let title = format!("Adding {} to {}", things(&paths), name_of(&file));
        self.start(title, glyph::ZIP, Ask::AddToZip { archive: file.clone(), folder, from: paths }, move |app, o| {
            app.say_failures("That couldn't be added", &o);
            app.archives.retain(|a| a.file != file);
            let ids: Vec<u32> = app.tabs.iter().flat_map(|t| &t.panes).filter(|p| matches!(&p.place, Place::Archive { file: f, .. } if *f == file)).map(|p| p.id).collect();
            if ids.is_empty() && o.failed.is_empty() && !o.stopped {
                app.toast(glyph::ZIP, format!("Added to {}", name_of(&file)));
            }
            ids.into_iter().for_each(|id| app.reload(id));
        });
    }

    /// Copies files from this PC to the open folder of an account.
    pub fn upload(&mut self, paths: Vec<PathBuf>) {
        if let Place::Cloud { account, trail } = self.here().place.clone() {
            self.upload_to(account, trail.last().map(|s| s.id.clone()).unwrap_or_default(), paths);
        }
    }
    pub fn upload_to(&mut self, account: String, folder: String, paths: Vec<PathBuf>) {
        let cancel = Cancel::new();
        let title = format!("Uploading {} to {}", things(&paths), self.names().account(&account));
        let id = self.own_job(title, glyph::CLOUD, cancel.clone());
        let source = self.source(&account);
        self.work.slow(move |tx| {
            let (mut total, mut count) = (0, 0);
            paths.iter().for_each(|p| measure(p, &mut total, &mut count));
            let mut t = Trip { tx: tx.clone(), id, cancel, base: 0, total, files: 0, count, last: Instant::now(), failed: Vec::new(), web: false };
            let mut names = Vec::new();
            match source.open(&tx) {
                Ok(p) => names.extend(paths.iter().filter_map(|f| t.up(&*p, f, &folder))),
                Err(e) => t.fail(PathBuf::new(), e),
            }
            let failed = t.failed;
            tx.send(move |app| {
                app.end_job(id);
                app.say_failures("Some files couldn't be uploaded", &Outcome { failed, ..Default::default() });
                app.account_changed(&account);
                let there = |p: &Pane| matches!(&p.place, Place::Cloud { account: a, trail } if *a == account && trail.last().map_or("", |s| s.id.as_str()) == folder);
                let mut open = false;
                for p in app.tabs.iter_mut().flat_map(|t| &mut t.panes).filter(|p| there(p)) {
                    p.want = names.iter().map(Into::into).collect();
                    open = true;
                }
                if !open && !names.is_empty() {
                    app.toast(glyph::CLOUD, format!("Uploaded {}", fmt::plural(names.len() as u64, "item", "items")));
                }
            });
        });
    }

    pub fn delete_remote(&mut self) {
        let p = self.here();
        let Some(Inner::Cloud { account, items }) = Inner::of(p) else {
            return self.warn("Files can't be taken out of an archive. Extract it, and compress it again without them.");
        };
        if !p.caps.delete {
            return self.warn("This account can only be read. You can allow changes in Settings.");
        }
        let what = Inner::Cloud { account: account.clone(), items: items.clone() }.what();
        let name = self.names().account(&account);
        self.confirm(&format!("Delete {what}?"), &format!("It goes to the trash of {name}, and can be brought back from there on the web."), "Delete", move |app| {
            let (items, id) = (items.clone(), account.clone());
            app.on_account(
                &account,
                move |p| items.iter().try_for_each(|i| p.delete(i, &Cancel::new())),
                move |app, r| {
                    if let Err(e) = r {
                        app.warn(e.to_string());
                    }
                    app.account_changed(&id);
                },
            );
        });
    }

    pub fn make_remote_folder(&mut self) {
        let Place::Cloud { account, trail } = self.here().place.clone() else { return };
        let folder = trail.last().map(|s| s.id.clone()).unwrap_or_default();
        let pane = self.here().id;
        self.prompt("New folder", glyph::NEW_FOLDER, "Name", "New folder", "Create", move |app, name| {
            let (id, folder) = (account.clone(), folder.clone());
            app.on_account(
                &account,
                move |p| p.make_dir(&folder, &name, &Cancel::new()),
                move |app, r| match r {
                    Ok(item) => {
                        app.account_changed(&id);
                        if let Some(p) = app.pane_by_id(pane) {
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
        let (Place::Cloud { account, .. }, Some(item)) = (p.place.clone(), p.list.remote.get(row).cloned()) else { return };
        // It shows at once, and the list is read again when it is done.
        p.list.rename(row, &new);
        let id = account.clone();
        self.on_account(
            &account,
            move |p| p.rename(&item, &new, &Cancel::new()),
            move |app, r| {
                match r {
                    Ok(item) => {
                        if let Some(p) = app.pane_by_id(pane) {
                            p.want = vec![item.name.into()];
                        }
                    }
                    Err(e) => app.warn(e.to_string()),
                }
                app.account_changed(&id);
            },
        );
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
    web: bool,
}

impl Trip {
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
                let (p, name) = (Progress { bytes: p.bytes + n, total_bytes: p.total_bytes.max(p.bytes + n), ..p }, name.to_string());
                tx.send(move |app| app.job_progress(id, p, name));
            }
        });
        self.last = last;
        self.base += size.unwrap_or(seen);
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
        self.total += below.iter().filter_map(|i| i.size).sum::<u64>();
        self.count += below.len() as u64;
        for i in &below {
            if self.cancel.is_cancelled() {
                break;
            }
            self.down(p, i, &path);
        }
        Some(path)
    }

    /// Returns the name it got.
    fn up(&mut self, p: &dyn Provider, path: &Path, folder: &str) -> Option<String> {
        let name = name_of(path);
        let r = if path.is_dir() {
            p.make_dir(folder, &name, &self.cancel.clone()).map(|made| {
                for e in std::fs::read_dir(path).into_iter().flatten().flatten() {
                    if self.cancel.is_cancelled() {
                        break;
                    }
                    self.up(p, &e.path(), &made.id);
                }
                made
            })
        } else {
            let size = std::fs::metadata(path).map(|m| m.len()).ok();
            self.run(&name, size, |c, step| p.upload(folder, path, c, step))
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
        Ok(m) if m.is_dir() => std::fs::read_dir(p).into_iter().flatten().flatten().for_each(|e| measure(&e.path(), bytes, files)),
        Ok(m) => {
            *bytes += m.len();
            *files += 1;
        }
        Err(_) => {}
    }
}

/// Removes files that were opened from inside something, by this window or by ones that are gone.
/// Whatever is still open in a program stays until the next time.
pub fn clean_up(own: bool) {
    let Some(all) = open_dir().parent().map(Path::to_path_buf) else { return };
    for e in std::fs::read_dir(all).into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() && own || pid != std::process::id() && !crate::sys::locks::is_running(pid) {
            remove(&e.path());
        }
    }
}

/// Removes something with everything in it, also what is marked as read-only.
pub fn remove(p: &Path) {
    let Ok(m) = std::fs::symlink_metadata(p) else { return };
    if m.is_dir() {
        std::fs::read_dir(p).into_iter().flatten().flatten().for_each(|e| remove(&e.path()));
        let _ = std::fs::remove_dir(p);
        return;
    }
    let mut may = m.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    may.set_readonly(false);
    let _ = std::fs::set_permissions(p, may);
    let _ = std::fs::remove_file(p);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, size: u64) -> archive::Entry {
        archive::Entry { path: path.into(), is_dir: size == 0, size, ..Default::default() }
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
    fn read_only_copies_can_be_removed() {
        let dir = std::env::temp_dir().join(format!("remove-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("x")).unwrap();
        let f = dir.join("x").join("a.txt");
        std::fs::write(&f, "a").unwrap();
        let mut may = std::fs::metadata(&f).unwrap().permissions();
        may.set_readonly(true);
        std::fs::set_permissions(&f, may).unwrap();
        remove(&dir);
        assert!(!dir.exists());
    }
}
