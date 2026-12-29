//! For tests: an app without a window, in a folder with real files, where time passes as fast as
//! the test wants it to.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::place::Place;
use super::App;
use crate::ui::wid::Wid;

pub struct Stage(pub App, pub PathBuf);

impl Stage {
    /// Opens a new folder with these files. Each one holds its own name.
    pub fn new(name: &str, files: &[&str]) -> Self {
        let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, f).unwrap();
        }
        let mut app = App::new(Default::default(), || {}, true);
        app.add_tab(vec![Place::Folder(dir.clone())], true);
        let mut s = Self(app, dir);
        s.until(|a| !matches!(a.here().state, super::pane::State::Loading));
        s
    }
    pub fn frame(&mut self) {
        let now = self.0.ui.now + 0.05;
        self.0.check_watches();
        self.0.frame(1100, 760, 1.0, now);
    }
    /// Goes on until something is the case.
    pub fn until(&mut self, f: impl Fn(&App) -> bool) {
        for _ in 0..1500 {
            self.frame();
            if f(&self.0) {
                return;
            }
            if let Some(then) = self.0.work.wait(Duration::from_millis(10)) {
                then(&mut self.0);
            }
        }
        panic!("this didn't happen in time");
    }
    /// Lets everything that is going on come to an end.
    pub fn settle(&mut self) {
        // A busy computer can take a while, but some jobs only go on when they get an answer.
        let (mut quiet, mut more) = (0, 400);
        while quiet < 12 {
            self.frame();
            match self.0.work.wait(Duration::from_millis(10)) {
                Some(then) => {
                    then(&mut self.0);
                    quiet = 0;
                }
                None if more > 0 && (self.0.work.is_busy() || !self.0.jobs.is_empty() && self.0.dialogs.is_empty()) => more -= 1,
                None => quiet += 1,
            }
        }
    }
    /// Waits for a dialog with this title, and tells what can be pressed in it.
    pub fn dialog(&mut self, title: &str) -> Vec<String> {
        self.0.ui.speech = Some(Default::default());
        self.until(|a| a.dialogs.last().is_some_and(|d| d.title == title));
        self.frame();
        self.frame();
        let s = self.0.ui.speech.take().unwrap_or_default();
        (self.0.form.base..).map_while(|i| s.name(Wid::Act(i)).map(String::from)).collect()
    }
    /// Presses one of those, by its number.
    pub fn press(&mut self, i: u16) {
        self.0.form_click(Wid::Act(self.0.form.base + i));
        self.frame();
    }
    /// Presses keys one after the other, such as "Down Ctrl+Space".
    pub fn keys(&mut self, all: &str) {
        for k in all.split_whitespace() {
            self.0.key(crate::cmd::Key::parse(k).unwrap());
            self.frame();
        }
    }
    /// Lets so many seconds go by.
    pub fn pass(&mut self, secs: f64) {
        self.0.ui.now += secs;
        self.settle();
    }
    pub fn write(&mut self, field: &'static str, text: &str) {
        self.0.focus_field(field);
        text.chars().for_each(|c| self.0.typed(c));
    }
    /// Every file in the folder, with what it holds: its first name.
    pub fn on_disk(&self) -> Vec<String> {
        fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, base, out);
                } else {
                    out.push(format!("{} = {}", p.strip_prefix(base).unwrap().to_string_lossy(), std::fs::read_to_string(&p).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.1, &self.1, &mut out);
        out.sort();
        out
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.1);
    }
}
