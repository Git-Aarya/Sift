//! Files that were opened from inside an archive or an account. What a program opens then is a copy
//! in a temporary folder, so whatever somebody does to it would be lost with it. This notices when
//! that happened anyway, offers a better place for the file, and never deletes it.

use std::ffi::OsStr;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fileops::{Answer, Clash, Retry, Watcher};

use super::jobs::things;
use super::App;
use crate::config::Config;
use crate::ui::glyph;

/// Where the copies go. Each window has a folder of its own.
pub fn open_dir() -> PathBuf {
    std::env::temp_dir().join("Sift").join("open").join(std::process::id().to_string())
}

/// Where copies go that somebody worked on, once the window they were opened from is gone.
fn kept_dir() -> PathBuf {
    Config::local_dir().join("kept")
}

/// A file next to a folder of copies that was made when it was complete. Whatever is newer was
/// done by somebody.
fn seal_of(dir: &Path) -> PathBuf {
    dir.with_extension("ready")
}

/// A junction can lead to somebody's originals.
fn linked(m: &std::fs::Metadata) -> bool {
    m.file_attributes() & crate::sys::list::REPARSE != 0
}

/// Marks copies as read-only, so that nobody takes one for the real thing, and remembers when.
pub fn seal(dir: &Path) {
    fn protect(p: &Path) {
        let Ok(m) = std::fs::symlink_metadata(p) else { return };
        if linked(&m) { return }
        if m.is_dir() {
            return std::fs::read_dir(p).into_iter().flatten().flatten().for_each(|e| protect(&e.path()));
        }
        let mut may = m.permissions();
        may.set_readonly(true);
        let _ = std::fs::set_permissions(p, may);
    }
    protect(dir);
    let _ = std::fs::write(seal_of(dir), "");
}

/// What programs leave next to a file while they have it open.
fn is_clutter(name: &OsStr) -> bool {
    let n = name.to_string_lossy().to_lowercase();
    n.starts_with("~$") || n.starts_with(".~") || n == "thumbs.db" || n == "desktop.ini" || [".tmp", ".swp", ".lock", ".crdownload"].iter().any(|e| n.ends_with(e))
}

/// What somebody changed in a folder of copies, or saved there.
fn worked_on(dir: &Path) -> Vec<PathBuf> {
    if std::fs::symlink_metadata(dir).is_ok_and(|m| linked(&m)) { return Vec::new() }
    let Ok(since) = std::fs::metadata(seal_of(dir)).map(|m| m.last_write_time()) else { return Vec::new() };
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let Ok(m) = e.metadata() else { continue };
            if linked(&m) { continue }
            if m.is_dir() {
                stack.push(e.path());
            } else if (m.last_write_time() > since || m.creation_time() > since) && !is_clutter(&e.file_name()) {
                out.push(e.path());
            }
        }
    }
    out
}

/// Answers for a move that nobody watches: never replace anything, never insist.
struct Alone;
impl Watcher for Alone {
    fn progress(&self, _: fileops::Progress, _: &Path) {}
    fn clash(&self, _: &Clash) -> Answer {
        Answer::KeepBoth
    }
    fn trouble(&self, _: &Path, _: &fileops::Error) -> Retry {
        Retry::Skip
    }
    fn go_on(&self) -> bool {
        true
    }
}

/// Puts a file where it stays. Returns whether it is safe there.
fn keep(file: &Path, to: &Path) -> bool {
    let Some(name) = file.file_name() else { return false };
    std::fs::create_dir_all(to).is_ok() && fileops::move_to(&[(file.into(), fileops::free_name(&to.join(name)))], &Alone).done.len() == 1
}

/// Removes copies that this window made, or ones that are gone. Whatever is still open in a
/// program stays until the next time.
pub fn clean_up(own: bool) {
    // Another program may still be reading what it was given a moment ago.
    for e in std::fs::read_dir(given_dir()).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|t| t.as_secs() > 86_400);
        if old {
            remove(&e.path());
        }
    }
    let Some(all) = open_dir().parent().map(Path::to_path_buf) else { return };
    for e in std::fs::read_dir(all).into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() && own || pid != std::process::id() && !crate::sys::locks::is_running(pid) {
            // A program may still be starting to show what was opened just before the window closed.
            let young = if pid == std::process::id() { Duration::from_secs(60) } else { Duration::ZERO };
            clear(&e.path(), &kept_dir(), young);
        }
    }
}

/// Where files go that are dragged out of an archive or account into another program.
pub fn given_dir() -> PathBuf {
    std::env::temp_dir().join("Sift").join("drag")
}

/// Removes one window's copies, except what somebody worked on, and what isn't as old as `young`.
fn clear(all: &Path, kept: &Path, young: Duration) {
    if std::fs::symlink_metadata(all).is_ok_and(|m| linked(&m)) { return }
    for e in std::fs::read_dir(all).into_iter().flatten().flatten() {
        let dir = e.path();
        if !dir.is_dir() {
            // Small pictures of photos on a phone, which nobody needs any more.
            if dir.extension().is_none_or(|x| x != "ready") {
                remove(&dir);
            }
            continue;
        }
        if !young.is_zero() && e.metadata().and_then(|m| m.created()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|t| t < young) {
            continue;
        }
        // All of them have to be tried, also after one that couldn't be moved.
        if worked_on(&dir).iter().filter(|f| !keep(f, kept)).count() == 0 {
            remove(&dir);
            // A program that still has one of them open may save it later.
            if matches!(dir.try_exists(), Ok(false)) {
                remove(&seal_of(&dir));
            }
        }
    }
    let _ = std::fs::remove_dir(all);
}

/// Removes something with everything in it, also what is marked as read-only.
pub fn remove(p: &Path) {
    let Ok(m) = std::fs::symlink_metadata(p) else { return };
    if linked(&m) {
        let _ = if m.file_attributes() & crate::sys::list::DIRECTORY != 0 { std::fs::remove_dir(p) } else { std::fs::remove_file(p) };
        return;
    }
    if m.is_dir() {
        std::fs::read_dir(p).into_iter().flatten().flatten().for_each(|e| remove(&e.path()));
        let _ = std::fs::remove_dir(p);
        return;
    }
    let (was, mut may) = (m.permissions(), m.permissions());
    #[allow(clippy::permissions_set_readonly_false)]
    may.set_readonly(false);
    let _ = std::fs::set_permissions(p, may);
    if std::fs::remove_file(p).is_err() {
        // A program still has it open, and nobody should save into a copy.
        let _ = std::fs::set_permissions(p, was);
    }
}

impl App {
    /// Looks after someone came back to the window, most likely from the program that has a copy
    /// open.
    pub fn check_copies(&mut self) {
        if self.opened.is_empty() {
            return;
        }
        let told = self.told_copies.clone();
        self.work.maybe(
            move || {
                let mut found: Vec<PathBuf> = std::fs::read_dir(open_dir()).ok()?.flatten().filter(|e| e.path().is_dir()).flat_map(|e| worked_on(&e.path())).collect();
                found.retain(|f| !told.contains(f));
                (!found.is_empty()).then_some(found)
            },
            |app, found| {
                app.told_copies.extend(found.iter().cloned());
                let text = format!("{} {} in a temporary folder", super::ops::capital(&things(&found)), if found.len() == 1 { "was saved" } else { "were saved" });
                app.toast_with(glyph::SAVE, text, "Move\u{2026}", move |app| app.send_files(found.clone(), true));
            },
        );
    }

    /// Tidies up after windows that are gone, and reminds of files that were kept.
    pub fn tidy_copies(&mut self) {
        self.work.maybe(
            || {
                clean_up(false);
                let n = std::fs::read_dir(kept_dir()).ok()?.flatten().filter(|e| e.path().is_file()).count();
                (n > 0).then_some(n)
            },
            |app, n| {
                if std::mem::replace(&mut app.told_kept, true) {
                    return;
                }
                let text = if n == 1 { "A file you changed was only a temporary copy. It was kept.".into() } else { format!("{n} files you changed were only temporary copies. They were kept.") };
                app.toast_with(glyph::SAVE, text, "Show", |app| app.go(super::place::Place::Folder(kept_dir())));
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn copies_leave_linked_folders_alone() {
        use std::os::windows::process::CommandExt;
        let root = std::env::temp_dir().join(format!("copies-link-{}", std::process::id()));
        let (all, other) = (root.join("open"), root.join("other"));
        let dir = all.join("1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir(&other).unwrap();
        let file = other.join("mine.txt");
        std::fs::write(&file, "mine").unwrap();
        assert!(std::process::Command::new("powershell.exe").creation_flags(0x08000000)
            .args(["-NoProfile", "-NonInteractive", "-Command", "New-Item -ItemType Junction -Path $env:TEST_LINK -Target $env:TEST_TARGET | Out-Null"])
            .env("TEST_LINK", dir.join("link")).env("TEST_TARGET", &other).status().unwrap().success());
        seal(&dir);
        let changed = file.metadata().unwrap().permissions().readonly();
        clear(&all, &root.join("kept"), Duration::ZERO);
        assert!(!changed && file.exists() && !all.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn late_save() {
        use std::os::windows::fs::OpenOptionsExt;
        let s = super::super::stage::Stage::new("late-save", &["open/1/report.txt"]);
        let (all, kept) = (s.1.join("open"), s.1.join("kept"));
        let path = all.join("1/report.txt");
        seal(&all.join("1"));
        let open = std::fs::File::options().read(true).share_mode(1).open(&path).unwrap();
        clear(&all, &kept, Duration::ZERO);
        assert!(path.exists());
        drop(open);
        std::thread::sleep(Duration::from_millis(40));
        std::fs::write(all.join("1/new.txt"), "saved later").unwrap();
        clear(&all, &kept, Duration::ZERO);
        assert_eq!(std::fs::read_to_string(kept.join("new.txt")).as_deref().ok(), Some("saved later"));
    }

    #[test]
    fn empty_save() {
        let s = super::super::stage::Stage::new("empty-save", &["open/1/original"]);
        let (all, kept) = (s.1.join("open"), s.1.join("kept"));
        seal(&all.join("1"));
        std::thread::sleep(Duration::from_millis(40));
        std::fs::write(all.join("1/empty.txt"), "").unwrap();
        clear(&all, &kept, Duration::ZERO);
        assert!(kept.join("empty.txt").is_file());
    }

    #[test]
    fn copies_somebody_worked_on_are_kept() {
        let dir = std::env::temp_dir().join(format!("copies-{}", std::process::id()));
        let (all, kept) = (dir.join("open"), dir.join("kept"));
        for d in ["1/Folder", "2", "3"] {
            std::fs::create_dir_all(all.join(d)).unwrap();
        }
        std::fs::write(all.join("1/Report.txt"), "as it was").unwrap();
        std::fs::write(all.join("1/Folder/Inside.txt"), "as it was").unwrap();
        std::fs::write(all.join("2/Report.txt"), "as it was").unwrap();
        std::fs::write(all.join("3/Half.bin"), "never finished").unwrap();
        seal(&all.join("1"));
        seal(&all.join("2"));
        assert!(std::fs::metadata(all.join("1/Folder/Inside.txt")).unwrap().permissions().readonly());
        assert!(worked_on(&all.join("1")).is_empty() && worked_on(&all.join("2")).is_empty());

        std::thread::sleep(Duration::from_millis(40));
        // Programs that save anyway put a new file in place of the old one.
        remove(&all.join("1/Report.txt"));
        std::fs::write(all.join("1/Report.txt"), "changed").unwrap();
        std::fs::write(all.join("1/Folder/New one.txt"), "added").unwrap();
        std::fs::write(all.join("1/~$Report.txt"), "clutter").unwrap();
        assert_eq!(worked_on(&all.join("1")).len(), 2);

        // Something with that name was kept before.
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(kept.join("Report.txt"), "earlier").unwrap();
        clear(&all, &kept, Duration::ZERO);
        assert!(!all.exists());
        let mut names: Vec<_> = std::fs::read_dir(&kept).unwrap().flatten().map(|e| (e.file_name().into_string().unwrap(), std::fs::read_to_string(e.path()).unwrap())).collect();
        names.sort();
        assert_eq!(names, [("New one.txt".into(), "added".into()), ("Report (2).txt".into(), "changed".into()), ("Report.txt".to_string(), "earlier".to_string())]);
        remove(&dir);
        assert!(!dir.exists());
    }

    #[test]
    fn copies_that_are_in_use_stay() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("copies-busy-{}", std::process::id()));
        let (all, kept) = (dir.join("open"), dir.join("kept"));
        std::fs::create_dir_all(all.join("1")).unwrap();
        std::fs::write(all.join("1/a.txt"), "as it was").unwrap();
        seal(&all.join("1"));
        std::thread::sleep(Duration::from_millis(40));
        let new = all.join("1/b.txt");
        std::fs::write(&new, "mine").unwrap();
        let open = std::fs::File::options().read(true).share_mode(1).open(&new).unwrap();
        clear(&all, &kept, Duration::ZERO);
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "mine");
        drop(open);
        clear(&all, &kept, Duration::ZERO);
        assert_eq!(std::fs::read_to_string(kept.join("b.txt")).unwrap(), "mine");
        assert!(!all.exists());
        remove(&dir);
    }
}
