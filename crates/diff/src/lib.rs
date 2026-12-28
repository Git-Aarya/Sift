//! What is different between two text files, or between two folders.

use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// One row of a side-by-side view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Row {
    /// Line numbers, counted from 0. `None` where that side has nothing here.
    pub left: Option<u32>,
    pub right: Option<u32>,
    pub same: bool,
    /// For rows with both sides that differ: what changed inside the line, as byte ranges.
    pub left_parts: Vec<Range<u32>>,
    pub right_parts: Vec<Range<u32>>,
}

/// What doesn't count as a difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ignore {
    /// Spaces and tabs, wherever they are in the line.
    pub space: bool,
    pub case: bool,
    /// Lines with nothing in them.
    pub blank_lines: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Text {
    pub rows: Vec<Row>,
    /// Lines only on the right, only on the left, and lines that differ.
    pub added: u32,
    pub removed: u32,
    pub changed: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Same,
    /// On both sides, with different contents. For folders: something in it differs.
    Different,
    OnlyLeft,
    OnlyRight,
    /// Couldn't be read, or is a file on one side and a folder on the other.
    Unclear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Side {
    pub size: u64,
    /// FILETIME ticks, UTC.
    pub modified: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Relative to the two folders.
    pub path: PathBuf,
    pub dir: bool,
    pub state: State,
    pub left: Option<Side>,
    pub right: Option<Side>,
    /// Why it's unclear, in plain words.
    pub why: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Folders {
    /// Reads files of the same size to be sure. Otherwise the same size and time count as the same.
    pub contents: bool,
    /// Hidden and system files too.
    pub hidden: bool,
}

mod folders;
mod text;
pub use folders::folders;
pub use text::{lines, text};
#[cfg(test)]
mod tests;
