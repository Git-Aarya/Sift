//! Everything that changes files, and the clipboard.

use std::path::PathBuf;

use super::{App, Focus};

impl App {
    pub fn copy_text(&mut self, _s: &str) {}
    pub fn clip_text(&self) -> Option<String> {
        None
    }
    pub fn can_paste(&self) -> bool {
        false
    }
    pub fn undo_label(&self) -> Option<String> {
        None
    }
    pub fn make_file(&mut self, _name: &str) {}
    pub fn open_files(&mut self, _positions: Vec<usize>) {}
    pub fn run_program(&mut self, _text: &str, _dir: Option<PathBuf>) {}
    pub fn copy_contents(&mut self) {}
    pub fn finish_rename(&mut self, _save: bool) {
        self.rename = None;
        self.focus = Focus::Files;
    }
}
