//! Folder listings arrive first. Each working tree shares one background inspection.
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use connect::Cancel;
use gfx::{FxMap, Rect};
use git::{State, Status};

use super::{App, Place, Tab, load::Run, menu::Item};
use crate::config::Column;
use crate::ui::{glyph, Cursor};

#[derive(Default)]
pub(super) struct Cache {
    roots: Arc<Mutex<FxMap<String, Arc<Mutex<Entry>>>>>,
    away: Option<Instant>,
}

#[derive(Default)]
struct Entry {
    checked: Option<Instant>,
    stamps: [Option<SystemTime>; 3],
    delay: Duration,
    result: Option<(Status, Arc<Branch>)>,
}

pub struct Branch {
    root: PathBuf,
    branch: Option<String>,
    commit: String,
    changed: usize,
    github: Option<String>,
}

fn github(config: &str) -> Option<String> {
    let mut remote = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') { remote = line.to_ascii_lowercase().starts_with("[remote \""); }
        let Some((key, value)) = line.split_once('=') else { continue };
        if !remote || !key.trim().eq_ignore_ascii_case("url") { continue }
        let url = value.trim().trim_matches('"').trim_end_matches('/');
        let Some(path) = ["https://github.com/", "git@github.com:", "ssh://git@github.com/", "git://github.com/"]
            .iter().find_map(|prefix| url.strip_prefix(prefix)) else { continue };
        let Some((owner, project)) = path.split_once('/') else { continue };
        let project = project.strip_suffix(".git").unwrap_or(project);
        if [owner, project].iter().all(|v| !matches!(*v, "" | "." | "..") && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))) {
            return Some(format!("https://github.com/{owner}/{project}"));
        }
    }
    None
}

fn remote(dot: &Path) -> Option<String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    let mut data = String::new();
    let f = std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(dot.join("config")).ok()?;
    if !f.metadata().ok()?.is_file() { return None }
    f.take(1 << 20).read_to_string(&mut data).ok()?;
    github(&data)
}

fn letter(state: State) -> u8 {
    match state {
        State::Ignored => b'!',
        State::Untracked => b'?',
        State::Added => b'A',
        State::Changed => b'M',
        State::Deleted => b'D',
        State::Conflict => b'U',
    }
}

impl Entry {
    fn inspect(&mut self, root: &Path, cancel: &Cancel, refresh: Option<Instant>) -> Option<&(Status, Arc<Branch>)> {
        let dot = root.join(".git");
        let stamps = ["index", "HEAD", "config"].map(|p| dot.join(p).symlink_metadata().ok()?.modified().ok());
        if let Some(last) = self.checked {
            if last.elapsed() < self.delay || (self.stamps == stamps && refresh.is_none_or(|at| at <= last)) {
                return self.result.as_ref();
            }
        }
        let start = Instant::now();
        let result = git::status(root, cancel.flag())?;
        let elapsed = start.elapsed();
        self.delay = if elapsed > Duration::from_secs(2) { elapsed * 20 } else { Duration::ZERO };
        self.checked = Some(Instant::now());
        self.stamps = stamps;
        self.result = result.ok().map(|status| {
            let branch = Branch {
                root: root.into(), branch: status.branch.clone(), commit: status.commit.clone(),
                changed: status.files.values().filter(|&&s| s != State::Ignored).count(),
                github: remote(&dot),
            };
            (status, Arc::new(branch))
        });
        self.result.as_ref()
    }
}

impl App {
    pub(super) fn read_git(&mut self, run: Run, refresh: bool) {
        if !self.cfg.git { return }
        let Some(p) = self.pane_by_id(run.id).filter(|p| run.is_of(p)) else { return };
        let Place::Folder(dir) = &p.place else { return };
        let (dir, cancel) = (dir.clone(), p.cancel.clone());
        let roots = self.repos.roots.clone();
        let refresh = refresh.then(Instant::now);
        self.work.run(move || {
            if cancel.is_cancelled() { return None }
            let root = git::root(&dir)?;
            let key = super::run::path_key(&root);
            let slot = {
                let mut entries = roots.lock().ok()?;
                if entries.len() >= 12 && !entries.contains_key(&key) {
                    let oldest = entries.iter().filter(|(_, e)| Arc::strong_count(e) == 1)
                        .min_by_key(|(_, e)| e.try_lock().ok().and_then(|v| v.checked)).map(|(k, _)| k.clone());
                    if let Some(k) = oldest { entries.remove(&k); }
                }
                entries.entry(key).or_default().clone()
            };
            let mut entry = slot.lock().ok()?;
            if cancel.is_cancelled() { return None }
            let (status, branch) = entry.inspect(&root, &cancel, refresh)?;
            let mut marks = FxMap::default();
            // Include the parent state for untracked or ignored subtrees.
            for item in dir.read_dir().ok()?.flatten() {
                if cancel.is_cancelled() { return None }
                if let Some(state) = status.of(&item.path()) {
                    marks.insert(item.file_name().into_encoded_bytes(), letter(state));
                }
            }
            Some((branch.clone(), marks))
        }, move |app, result| {
            let cfg = &app.cfg;
            if !cfg.git { return }
            let Some(p) = app.tabs.iter_mut().flat_map(Tab::lists_mut).find(|p| run.is_of(p)) else { return };
            p.extra.git.clear();
            p.extra.branch = result.map(|(branch, marks)| {
                for i in 0..p.list.len() {
                    if let Some(&mark) = marks.get(p.list.name_bytes(i)) { p.extra.git.insert(i as u32, mark); }
                }
                branch
            });
            if p.view.sort == Column::Git { p.arrange(cfg); }
        });
    }

    fn refresh_git(&mut self) {
        let runs: Vec<_> = self.tabs.iter_mut().flat_map(Tab::lists_mut).filter(|p| matches!(p.place, Place::Folder(_)))
            .map(|p| Run::current(p)).collect();
        for run in runs { self.read_git(run, true); }
    }

    pub(super) fn git_focus(&mut self, on: bool) {
        if !self.cfg.git { return }
        if !on {
            self.repos.away = Some(Instant::now());
        } else if self.repos.away.take().is_some_and(|at| at.elapsed() >= Duration::from_secs(5)) {
            self.refresh_git();
        }
    }

    pub(super) fn git_setting(&mut self) {
        if self.cfg.git { return self.refresh_git() }
        self.repos = Cache::default();
        for p in self.tabs.iter_mut().flat_map(Tab::lists_mut) {
            p.extra.branch = None;
            p.extra.git.clear();
            if p.view.sort == Column::Git { p.arrange(&self.cfg); }
        }
    }

    pub(super) fn draw_branch(&mut self, r: Rect, branch: Arc<Branch>) {
        let name = branch.branch.as_ref().unwrap_or(&branch.commit);
        let label = if branch.changed == 0 { name.clone() } else { format!("{name}   \u{00b7}   {} changed", branch.changed) };
        let width = self.ui.c.measure(&label, self.ui.f.small) + 34.0;
        let mut b = Rect::new(r.x, r.y + 3.0, r.w.min(width), r.h - 6.0);
        let id = self.on_drop_down(b, move |app| {
            let mut items = Vec::new();
            if let Some(name) = branch.branch.clone() {
                items.push(Item::new("Copy branch name", glyph::COPY, move |a| a.copy_said(&name, "the branch name")));
            }
            let commit = branch.commit.clone();
            let empty = commit.is_empty();
            items.push(Item::new("Copy commit", glyph::COPY, move |a| a.copy_said(&commit, "the commit")).off(empty));
            if let Some(dir) = app.here().place.folder().map(Path::to_owned) {
                items.push(Item::new("Open terminal here", glyph::TERMINAL, move |a| {
                    let (exe, args) = super::ops::terminal(&a.cfg.terminal, &dir);
                    a.launch(&exe, &args, Some(dir.clone()), |a, o| {
                        if !o.failed.is_empty() { a.warn("Couldn\u{2019}t open the terminal"); }
                    });
                }).line());
            }
            let root = branch.root.clone();
            items.push(Item::new("Go to the top of the repository", glyph::FOLDER, move |a| a.go(Place::Folder(root.clone()))));
            if let Some(url) = branch.github.clone() {
                items.push(Item::new("Show on GitHub", glyph::GLOBE, move |a| a.open_page(&url)));
            }
            items
        });
        self.ui.hit_with(id, b, Cursor::Hand, Some(&label));
        self.ui.wash(id, b, 5.0);
        self.ui.focus_ring(id, b, 5.0);
        self.ui.c.icon(glyph::BRANCH, b.cut_left(24.0), 13.0, self.ui.t.link);
        self.ui.small(&label, b, self.ui.t.text2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn remote_links() {
        assert_eq!(github("[remote \"origin\"]\nurl = git@github.com:example/project.git").as_deref(), Some("https://github.com/example/project"));
        assert!(github("[remote \"origin\"]\nurl = https://github.com/example/..").is_none());
        assert!(github("[remote \"origin\"]\nurl = https://github.com.invalid/example/project").is_none());
    }

    #[test]
    fn cached_status_and_sorted_rows() {
        let root = std::env::temp_dir().join(format!("sift-repo-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        assert!(git::root(&root).is_none());
        let dot = root.join(".git");
        fs::create_dir(&dot).unwrap();
        fs::write(dot.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        fs::write(root.join("a.log"), "").unwrap();
        let mut entry = Entry::default();
        let stop = Cancel::new();
        let branch = entry.inspect(&root, &stop, None).unwrap().1.clone();
        fs::write(root.join("z.txt"), "").unwrap();
        assert!(Arc::ptr_eq(&branch, &entry.inspect(&root, &stop, None).unwrap().1));
        let fresh = entry.inspect(&root, &stop, Some(Instant::now())).unwrap();
        assert_eq!(fresh.0.of(&root.join("z.txt")), Some(State::Untracked));
        fs::write(dot.join("HEAD"), "1".repeat(40)).unwrap();
        entry.stamps[1] = None;
        assert_eq!(entry.inspect(&root, &stop, None).unwrap().1.commit, "1111111");
        let mut app = App::new(Default::default(), || {}, true);
        app.add_tab(vec![Place::Folder(root.clone())], true);
        let id = app.here().id;
        let p = app.pane_by_id(id).unwrap();
        p.view.sort = Column::Git;
        p.view.down = true;
        while app.here().extra.branch.is_none() {
            app.work.wait(Duration::from_secs(5)).unwrap()(&mut app);
        }
        let p = app.here();
        for &row in &p.order {
            let expected = match p.list.name_bytes(row as usize) {
                b"a.log" => b'!',
                b"z.txt" | b".gitignore" => b'?',
                _ => continue,
            };
            assert_eq!(p.extra.git.get(&row), Some(&expected));
        }
        assert!(p.extra.git.len() >= 2);
        app.cfg.git = false;
        app.git_setting();
        assert!(app.here().extra.git.is_empty() && app.here().extra.branch.is_none());
        drop(app);
        fs::remove_dir_all(root).unwrap();
    }
}
