//! Mistakes in the program itself. They must not cost anybody their window, and they are written
//! down in a file on this PC, so they can be found and fixed.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use super::fmt;
use crate::config::Config;

/// The file starts to forget the oldest ones when it is larger than this.
const MOST: u64 = 64 << 10;

/// What is known about the file: nothing (0), that somebody is looking (1), that there is none (2)
/// or that there is one (3).
static KNOWN: AtomicU8 = AtomicU8::new(0);

pub fn file() -> PathBuf {
    Config::local_dir().join("errors.txt")
}

/// Whether anything went wrong so far, as far as this process knows.
pub fn any() -> bool {
    KNOWN.load(Relaxed) == 3
}

/// The work that finds it out, for whoever asks first. Everybody after that gets nothing.
pub fn look() -> Option<fn()> {
    let first = KNOWN.compare_exchange(0, 1, Relaxed, Relaxed).is_ok();
    first.then_some(|| {
        let there = file().exists();
        let _ = KNOWN.compare_exchange(1, if there { 3 } else { 2 }, Relaxed, Relaxed);
    })
}

/// From now on, everything that goes wrong in this process gets a line in the file. `who` is the
/// part of the program that it runs.
pub fn keep(who: &'static str) {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        if note(&file(), who, &at, info.payload_as_str().unwrap_or("no reason given")).is_ok() {
            KNOWN.store(3, Relaxed);
        }
        usual(info);
    }));
}

fn note(file: &Path, who: &str, at: &str, what: &str) -> std::io::Result<()> {
    let t = fmt::local(fmt::now()).unwrap_or_default();
    let when = format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let line = format!("{when}  {}  {who}  {at}  {}\r\n", env!("CARGO_PKG_VERSION"), what.replace(['\r', '\n'], " "));
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    if std::fs::metadata(file).is_ok_and(|m| m.len() > MOST) {
        let old = std::fs::read(file)?;
        let newer = &old[old.len() / 2..];
        let from = newer.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
        std::fs::write(file, &newer[from..])?;
    }
    File::options().create(true).append(true).open(file)?.write_all(line.as_bytes())
}

/// Runs something that must not take the program down with it. None when it went wrong.
pub fn careful<R>(f: impl FnOnce() -> R) -> Option<R> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_down_and_forgotten() {
        let dir = std::env::temp_dir().join(format!("errors-test-{}", std::process::id()));
        let f = dir.join("deeper").join("errors.txt");
        note(&f, "window", "src\\a.rs:3", "one\nand more").unwrap();
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.ends_with("  window  src\\a.rs:3  one and more\r\n") && text.lines().count() == 1, "{text}");
        for i in 0..1200 {
            note(&f, "window", "src\\a.rs:3", &format!("number {i}, and a few words so that it fills up")).unwrap();
        }
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.len() < 70_000 && text.contains("number 1199,") && !text.contains("number 1,"));
        assert!(text.lines().all(|l| l.starts_with("20")), "lines stay whole");
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!((careful(|| 3), careful(|| -> u8 { panic!("on purpose") })), (Some(3), None));
    }
}
