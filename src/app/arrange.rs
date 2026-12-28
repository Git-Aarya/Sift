//! Filtering, sorting and grouping. The listing itself never moves: this makes a list of row
//! numbers in the order they are shown.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use gfx::{FxMap, FxSet};

use crate::config::{Column, Group, View};
use crate::sys::fmt::{self, Ticks, DAY};
use crate::sys::kind::{self, Kind};
use crate::sys::list::{Listing, SYSTEM};
use crate::sys::sort;

/// Marks that don't come from the file system, by row number.
#[derive(Default)]
pub struct Extra {
    pub tags: FxMap<u32, Vec<u8>>,
    pub colors: FxMap<u32, u8>,
    /// Rows with a note.
    pub notes: FxSet<u32>,
    /// Git status letters: M modified, A added, ? new, ! ignored and so on.
    pub git: FxMap<u32, u8>,
    pub branch: Option<std::sync::Arc<super::repo::Branch>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    /// Position of its first item in the order.
    pub start: usize,
    pub title: String,
}

pub struct Rules<'a> {
    pub view: &'a View,
    pub show_hidden: bool,
    pub show_system: bool,
    pub folders_first: bool,
    pub filter: &'a index::Query,
    pub today: Ticks,
}

#[derive(Clone, Copy)]
struct Key {
    group: u32,
    /// 0 for folders when they go first.
    file: u8,
    num: u64,
    name: u64,
    at: u32,
}

/// Ranks for a column of text, so rows compare by number.
fn ranks(n: usize, text: impl Fn(usize) -> String) -> Vec<u64> {
    let all: Vec<String> = (0..n).map(text).collect();
    let mut order: BTreeMap<&str, u64> = all.iter().map(|s| (s.as_str(), 0)).collect();
    order.values_mut().enumerate().for_each(|(i, v)| *v = i as u64);
    all.iter().map(|s| order[s.as_str()]).collect()
}

fn size_class(e: &crate::sys::list::Entry) -> (u32, &'static str) {
    const MB: u64 = 1 << 20;
    match e.known_size() {
        _ if e.is_dir() => (0, "Folders"),
        Some(n) if n >= 1024 * MB => (1, "Huge: over 1 GB"),
        Some(n) if n >= 100 * MB => (2, "Large: 100 MB to 1 GB"),
        Some(n) if n >= MB => (3, "Medium: 1 to 100 MB"),
        Some(n) if n >= 1 => (4, "Small: under 1 MB"),
        Some(_) => (5, "Empty"),
        None => (6, "Unknown size"),
    }
}

/// Today and yesterday, then the week, then whole months, newest first.
fn date_class(t: Ticks, today: Ticks) -> u32 {
    if t <= 0 {
        return u32::MAX;
    }
    if t >= today {
        return 0;
    }
    if t >= today - DAY {
        return 1;
    }
    if t >= today - 6 * DAY {
        return 2;
    }
    fmt::local(t).map_or(u32::MAX, |l| 1_000_000 - (l.wYear as u32 * 12 + l.wMonth as u32))
}

fn first_letter(name: &[u8]) -> u32 {
    match String::from_utf8_lossy(&name[..name.len().min(4)]).chars().next().map(|c| c.to_uppercase().next().unwrap_or(c)) {
        Some(c) if c.is_alphabetic() => c as u32,
        Some(c) if c.is_ascii_digit() => 1,
        _ => 0,
    }
}

pub fn arrange(l: &Listing, extra: &Extra, r: &Rules) -> (Vec<u32>, Vec<Section>) {
    let v = r.view;
    let filtering = !r.filter.is_empty();
    let text = match v.sort {
        Column::Type => ranks(l.len(), |i| kind::type_name(l.entries[i].kind, l.ext(i)).to_lowercase()),
        Column::Ext => ranks(l.len(), |i| String::from_utf8_lossy(l.ext(i)).to_lowercase()),
        Column::Folder => {
            let dirs = ranks(l.dirs.len(), |i| l.dirs[i].to_string_lossy().to_lowercase());
            l.entries.iter().map(|e| dirs.get(e.dir as usize).copied().unwrap_or(0)).collect()
        }
        Column::From if !l.remote.is_empty() => ranks(l.len(), |i| l.remote[i].who.to_lowercase()),
        Column::Note if !l.remote.is_empty() => ranks(l.len(), |i| l.remote[i].note.to_lowercase()),
        _ => Vec::new(),
    };
    let mut keys: Vec<Key> = Vec::with_capacity(l.len());
    for (i, e) in l.entries.iter().enumerate() {
        if (e.is_hidden() && !r.show_hidden) || (e.attrs & SYSTEM != 0 && e.is_hidden() && !r.show_system) {
            continue;
        }
        let name = l.name_bytes(i);
        if filtering && !r.filter.matches(name, l.ext(i), e.known_size().unwrap_or(0), e.modified as u64, e.attrs) {
            continue;
        }
        let num = match v.sort {
            Column::Modified => e.modified as u64,
            Column::Created => e.created as u64,
            // Unknown sizes sort as the smallest, so measured folders come out on top.
            Column::Size => e.known_size().map_or(0, |s| s + 1),
            Column::Tags => extra.tags.get(&(i as u32)).and_then(|t| t.first()).map_or(99, |&t| t as u64),
            Column::Git => extra.git.get(&(i as u32)).map_or(0, |&g| g as u64),
            Column::Rank => i as u64,
            _ => text.get(i).copied().unwrap_or(0),
        };
        let group = match v.group {
            Group::None => 0,
            Group::Type => e.kind as u32,
            Group::Date => date_class(e.modified, r.today),
            Group::Size => size_class(e).0,
            Group::Letter => first_letter(name),
        };
        keys.push(Key { group, file: (r.folders_first && v.sort != Column::Rank && !e.is_dir()) as u8, num: if v.down { !num } else { num }, name: sort::key(name), at: i as u32 });
    }
    let by_name = v.sort == Column::Name;
    let order = |a: &Key, b: &Key| {
        let names = || a.name.cmp(&b.name).then_with(|| sort::natural(l.name_bytes(a.at as usize), l.name_bytes(b.at as usize)));
        let names = || if by_name && v.down { names().reverse() } else { names() };
        a.group.cmp(&b.group).then(a.file.cmp(&b.file)).then(if by_name { Ordering::Equal } else { a.num.cmp(&b.num) }).then_with(names)
    };
    keys.sort_unstable_by(order);

    let mut sections = Vec::new();
    if v.group != Group::None {
        let mut last = None;
        for (i, k) in keys.iter().enumerate() {
            if last != Some(k.group) {
                last = Some(k.group);
                let e = &l.entries[k.at as usize];
                let title = match v.group {
                    Group::Type => e.kind.title().into(),
                    Group::Size => size_class(e).1.into(),
                    Group::Date => match k.group {
                        0 => "Today".into(),
                        1 => "Yesterday".into(),
                        2 => "Earlier this week".into(),
                        u32::MAX => "No date".into(),
                        _ => fmt::month(e.modified),
                    },
                    _ => match k.group {
                        0 => "Symbols".into(),
                        1 => "0 \u{2013} 9".into(),
                        c => char::from_u32(c).unwrap_or('?').to_string(),
                    },
                };
                sections.push(Section { start: i, title });
            }
        }
    }
    (keys.iter().map(|k| k.at).collect(), sections)
}

/// Whether a folder is mostly pictures, which are easier to find by looking than by name.
pub fn mostly_pictures(l: &Listing) -> bool {
    let files = l.entries.iter().filter(|e| !e.is_dir() && !e.is_hidden());
    let (all, pictures) = files.fold((0, 0), |(a, p), e| (a + 1, p + matches!(e.kind, Kind::Image | Kind::Video) as usize));
    all >= 4 && pictures * 10 >= all * 7
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::list::{Meta, DIRECTORY, HIDDEN};

    fn list() -> Listing {
        let mut l = Listing::of("C:\\x".into());
        let day = |n: i64| fmt::now() - n * DAY;
        for (n, size, days, attrs) in [("b.txt", 10, 0, 0), ("folder 10", 0, 1, DIRECTORY), ("a.png", 2 << 20, 400, 0), ("folder 2", 0, 3, DIRECTORY), ("C.txt", 0, 1, 0), (".secret", 5, 0, HIDDEN)] {
            l.push(n, Meta { size, modified: day(days), attrs, ..Default::default() });
        }
        l
    }
    fn names(view: View, hidden: bool) -> (Vec<String>, Vec<String>) {
        let l = list();
        let q = index::Query::default();
        let (o, s) = arrange(&l, &Extra::default(), &Rules { view: &view, show_hidden: hidden, show_system: false, folders_first: true, filter: &q, today: fmt::today() });
        (o.iter().map(|&i| l.name(i as usize).into_owned()).collect(), s.into_iter().map(|s| format!("{} {}", s.start, s.title)).collect())
    }

    #[test]
    fn sorts_by_each_column() {
        assert_eq!(names(View::default(), false).0, ["folder 2", "folder 10", "a.png", "b.txt", "C.txt"]);
        assert_eq!(names(View { down: true, ..Default::default() }, false).0, ["folder 10", "folder 2", "C.txt", "b.txt", "a.png"]);
        assert_eq!(names(View { sort: Column::Size, down: true, ..Default::default() }, false).0, ["folder 2", "folder 10", "a.png", "b.txt", "C.txt"]);
        assert_eq!(names(View { sort: Column::Modified, down: true, ..Default::default() }, false).0, ["folder 10", "folder 2", "b.txt", "C.txt", "a.png"]);
        assert_eq!(names(View::default(), true).0.len(), 6);
    }

    #[test]
    fn groups_start_where_they_should() {
        let (n, s) = names(View { group: Group::Type, ..Default::default() }, false);
        assert_eq!(n, ["folder 2", "folder 10", "a.png", "b.txt", "C.txt"]);
        assert_eq!(s, ["0 Folders", "2 Images", "3 Text"]);
        let (_, s) = names(View { group: Group::Size, ..Default::default() }, false);
        assert_eq!(s, ["0 Folders", "2 Medium: 1 to 100 MB", "3 Small: under 1 MB", "4 Empty"]);
        let (_, s) = names(View { group: Group::Date, ..Default::default() }, false);
        assert_eq!(s.len(), 4);
        assert_eq!(s[0], "0 Today");
    }
}
