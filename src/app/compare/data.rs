use super::super::work::Tx;
use super::*;
use std::fs::{self, File};
use std::io::{self, Read};
use std::ops::Range;
use std::os::windows::fs::MetadataExt;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) enum Content {
    #[default]
    Waiting,
    Message(String),
    Binary(bool),
    Text(Text),
    Tree(Tree),
}

pub(super) fn details(p: &Path) -> io::Result<(bool, diff::Side)> {
    let m = fs::metadata(p)?;
    Ok((m.is_dir(), diff::Side { size: m.len(), modified: m.last_write_time() }))
}

const LIMIT: u64 = 8 << 20;
fn bytes(p: &Path, cancel: &Cancel) -> io::Result<Vec<u8>> {
    let mut f = File::open(p)?.take(LIMIT + 1);
    let mut out = Vec::new();
    let mut chunk = [0; 65536];
    while !cancel.is_cancelled() {
        let n = f.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

pub(super) fn read(
    paths: &[PathBuf; 2],
    options: Options,
    cancel: &Cancel,
    run: Run,
    tx: &Tx,
    meta: &mut Option<[diff::Side; 2]>,
) -> io::Result<Content> {
    let [a, b] = paths;
    let (dir, l) = details(a)?;
    let (other, r) = details(b)?;
    if dir != other {
        return Ok(Content::Message(MIXED.into()));
    }
    if dir {
        let how = diff::Folders { contents: true, hidden: options.hidden };
        let mut last = Instant::now();
        let entries = diff::folders(
            a,
            b,
            how,
            &mut |n, _| {
                if last.elapsed() >= Duration::from_millis(60) {
                    last = Instant::now();
                    tx.send(move |app| {
                        if let Some(c) = app.comparing(run) {
                            c.progress = Some(n);
                        }
                    });
                }
            },
            cancel.flag(),
        )?;
        return Ok(Content::Tree(Tree::new(entries, options.filter)));
    }
    *meta = Some([l, r]);
    let size = |n| if n > LIMIT && fmt::size(n) == "8 MB" { format!("{} bytes", fmt::count(n)) } else { fmt::size(n) };
    let large = || Content::Message(format!("Too large to compare ({} and {}). Choose files up to 8 MB each", size(l.size), size(r.size)));
    if l.size.max(r.size) > LIMIT {
        return Ok(large());
    }
    let (x, y) = (bytes(a, cancel)?, bytes(b, cancel)?);
    if x.len().max(y.len()) > LIMIT as usize {
        return Ok(large());
    }
    let decode = |v: &[u8]| {
        let s = convert::decode_text(v);
        let mut chars = s.chars().take(8192);
        (!chars.any(|ch| ch.is_control() && !ch.is_whitespace())).then_some(s)
    };
    let (Some(left), Some(right)) = (decode(&x), decode(&y)) else {
        return Ok(Content::Binary(x.len() == y.len() && x.chunks(65536).zip(y.chunks(65536)).all(|(u, v)| !cancel.is_cancelled() && u == v)));
    };
    drop((x, y));
    let (x, y) = (left, right);
    let Some(d) = diff::text(&x, &y, options.ignore, cancel.flag()) else { return Ok(Content::Waiting) };
    let files = [Code::new(x, a, cancel), Code::new(y, b, cancel)];
    let mut text = Text { files, rows: d.rows, shown: Vec::new(), changes: Vec::new(), blocks: Vec::new(), current: None };
    text.fold(options.only);
    Ok(Content::Text(text))
}

pub(super) struct Code {
    pub text: String,
    pub tokens: Vec<(u32, syntax::Token)>,
    pub lines: Vec<Range<usize>>,
    pub width: usize,
}

pub(super) fn columns(s: &str, at: usize) -> usize {
    if s.is_ascii() && !s.contains('\t') {
        return at + s.len();
    }
    s.chars().fold(at, |n, ch| if ch == '\t' { n + 4 - n % 4 } else { n + 1 })
}

impl Code {
    fn new(s: String, path: &Path, cancel: &Cancel) -> Self {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
        let lang = syntax::lang(&ext, &name, s.lines().next().unwrap_or(""));
        let mut state = syntax::State::default();
        let (mut lines, mut parts, mut tokens) = (Vec::new(), Vec::new(), Vec::new());
        let mut width = 0;
        for line in diff::lines(&s) {
            if cancel.is_cancelled() {
                break;
            }
            let at = line.as_ptr() as usize - s.as_ptr() as usize;
            lines.push(at..at + line.len());
            width = width.max(columns(line, 0));
            if let Some(lang) = lang {
                tokens.clear();
                if line.len() <= 20000 {
                    syntax::line(lang, &mut state, line, &mut tokens);
                }
                parts.extend(tokens.iter().map(|&(end, t)| (at as u32 + end, t)));
                if !line.is_empty() && tokens.is_empty() {
                    parts.push(((at + line.len()) as u32, syntax::Token::Plain));
                }
            }
        }
        Self { text: s, tokens: parts, lines, width }
    }
}

pub(super) struct Text {
    pub files: [Code; 2],
    pub rows: Vec<diff::Row>,
    pub shown: Vec<Range<usize>>,
    /// Every shown row that differs.
    pub changes: Vec<usize>,
    /// Where a run of such rows begins: what people count as one difference.
    pub blocks: Vec<usize>,
    pub current: Option<usize>,
}

fn folded(rows: &[diff::Row], only: bool) -> Vec<Range<usize>> {
    let mut shown = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        let start = i;
        if !rows[i].same {
            shown.push(i..i + 1);
            i += 1;
            continue;
        }
        while i < rows.len() && rows[i].same {
            i += 1;
        }
        if only {
            continue;
        }
        if i - start > 7 {
            shown.extend((start..start + 3).map(|j| j..j + 1));
            shown.push(start + 3..i - 3);
            shown.extend((i - 3..i).map(|j| j..j + 1));
        } else {
            shown.extend((start..i).map(|j| j..j + 1));
        }
    }
    shown
}

pub(super) fn next(changes: &[usize], at: Option<usize>, back: bool) -> Option<usize> {
    if back {
        let end = at.map_or(changes.len(), |n| changes.partition_point(|&i| i < n));
        changes[..end].last().or(changes.last()).copied()
    } else {
        let start = at.map_or(0, |n| changes.partition_point(|&i| i <= n));
        changes.get(start).or(changes.first()).copied()
    }
}

impl Text {
    pub fn fold(&mut self, only: bool) {
        self.shown = folded(&self.rows, only);
        self.reindex();
    }
    fn reindex(&mut self) {
        self.current = None;
        self.changes = self.shown.iter().enumerate().filter_map(|(i, r)| (!self.rows[r.start].same).then_some(i)).collect();
        let shown = &self.shown;
        let starts = |k: usize, i: usize| k == 0 || self.changes[k - 1] + 1 != i || shown[i - 1].end != shown[i].start;
        self.blocks = self.changes.iter().enumerate().filter(|&(k, &i)| starts(k, i)).map(|(_, &i)| i).collect();
    }
    /// All rows of the difference that begins at `i`.
    pub fn block(&self, i: usize) -> Range<usize> {
        let at = |i: usize| self.changes.partition_point(|&c| c < i);
        let next = self.blocks.get(self.blocks.partition_point(|&b| b <= i)).map_or(self.changes.len(), |&b| at(b));
        i..i + (next - at(i))
    }
    pub fn expand(&mut self, i: usize) {
        if let Some(r) = self.shown.get(i).cloned() {
            self.shown.splice(i..=i, r.map(|j| j..j + 1));
            self.reindex();
        }
    }
}

#[derive(Default)]
pub(super) struct Tree {
    pub entries: Vec<diff::Entry>,
    pub shown: Vec<usize>,
    pub counts: [usize; 5],
    pub picked: std::collections::BTreeSet<usize>,
    pub cursor: Option<usize>,
    anchor: usize,
}

impl Tree {
    fn new(mut entries: Vec<diff::Entry>, filter: u8) -> Self {
        // A missing subtree is copied as a unit. Never also submit its children.
        let mut skip: Option<PathBuf> = None;
        let mut counts = [0; 5];
        entries.retain(|e| {
            if skip.as_ref().is_some_and(|p| e.path.starts_with(p)) {
                return false;
            }
            skip = (e.dir && matches!(e.state, OnlyLeft | OnlyRight)).then(|| e.path.clone());
            counts[0] += 1;
            counts[index(e.state)] += 1;
            true
        });
        let mut t = Self { entries, counts, ..Default::default() };
        t.filter(filter);
        t
    }
    pub fn filter(&mut self, filter: u8) {
        self.shown = self.entries.iter().enumerate().filter_map(|(i, e)| (filter & (1 << index(e.state)) != 0).then_some(i)).collect();
        self.picked.clear();
        self.cursor = None;
        self.anchor = 0;
    }
    pub fn select(&mut self, i: usize, ctrl: bool, shift: bool) {
        if i >= self.shown.len() {
            return;
        }
        self.cursor = Some(i);
        if !ctrl {
            self.picked.clear();
        }
        if shift {
            self.picked.extend(i.min(self.anchor)..=i.max(self.anchor));
        } else {
            self.anchor = i;
            if !self.picked.insert(i) {
                self.picked.remove(&i);
            }
        }
    }
    /// What gets copied where: the rows that are marked, or all that are shown.
    pub fn pairs(&self, from: &Path, to: &Path, right: bool) -> Vec<(PathBuf, PathBuf)> {
        let mut pairs = Vec::new();
        let mut subtree: Option<&Path> = None;
        for (pos, &i) in self.shown.iter().enumerate() {
            let e = &self.entries[i];
            if !self.picked.is_empty() && !subtree.is_some_and(|p| e.path.starts_with(p)) {
                if !self.picked.contains(&pos) {
                    continue;
                }
                subtree = (e.dir && e.state == Different).then_some(e.path.as_path());
            }
            match e.state {
                Different if !e.dir => {}
                OnlyLeft if right => {}
                OnlyRight if !right => {}
                _ => continue,
            }
            pairs.push((from.join(&e.path), to.join(&e.path)));
        }
        pairs
    }
}

pub(super) fn index(state: diff::State) -> usize {
    match state {
        Different | Unclear => 1,
        OnlyLeft => 2,
        OnlyRight => 3,
        Same => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn context_and_changes() {
        let mut rows = vec![diff::Row { same: true, ..Default::default() }; 20];
        rows[0].same = false;
        rows[19].same = false;
        let f = folded(&rows, false);
        assert_eq!(f[4], 4..16);
        assert_eq!(f.len(), 9);
        assert_eq!(folded(&rows, true), [0..1, 19..20]);
        assert_eq!(next(&[0, 8], Some(8), false), Some(0));
        assert_eq!(next(&[0, 8], Some(0), true), Some(8));
        assert_eq!(next(&[0, 8], None, false), Some(0));
        assert_eq!(next(&[], None, true), None);
    }
    #[test]
    fn neighbours_are_one_difference() {
        let mut rows = vec![diff::Row { same: true, ..Default::default() }; 30];
        for i in [0, 1, 2, 9, 28, 29] {
            rows[i].same = false;
        }
        let code = || Code { text: String::new(), tokens: Vec::new(), lines: Vec::new(), width: 0 };
        let mut t = Text { files: [code(), code()], rows, shown: Vec::new(), changes: Vec::new(), blocks: Vec::new(), current: None };
        t.fold(false);
        let rows_of = |t: &Text| t.blocks.iter().map(|&b| t.block(b).map(|i| t.shown[i].start).collect()).collect::<Vec<Vec<usize>>>();
        assert_eq!(rows_of(&t), [vec![0, 1, 2], vec![9], vec![28, 29]]);
        // Side by side on the screen, but not in the file.
        t.fold(true);
        assert_eq!(t.shown.len(), 6);
        assert_eq!(rows_of(&t), [vec![0, 1, 2], vec![9], vec![28, 29]]);
    }
    #[test]
    fn large_folder_filters() {
        let entries = (0..20_000)
            .map(|i| diff::Entry {
                path: format!("file-{i}").into(),
                dir: false,
                state: if i % 2 == 0 { OnlyLeft } else { Same },
                left: None,
                right: None,
                why: None,
            })
            .collect();
        let mut tree = Tree::new(entries, 14);
        assert_eq!(tree.shown.len(), 10_000);
        tree.filter(30);
        tree.select(0, false, false);
        tree.select(19_999, false, true);
        assert_eq!(tree.picked.len(), 20_000);
        tree.filter(16);
        assert!(tree.picked.is_empty());
        assert_eq!(tree.shown.last(), Some(&19_999));
    }

    #[test]
    fn copy_direction_and_selection() {
        let item = |path: &str, dir, state| diff::Entry { path: path.into(), dir, state, left: None, right: None, why: None };
        let mut t = Tree::new(
            vec![
                item("a", true, OnlyLeft),
                item("a/b", false, OnlyLeft),
                item("c", false, OnlyRight),
                item("d", true, Different),
                item("d/e", false, Different),
                item("f", false, Unclear),
                item("g", false, Same),
            ],
            14,
        );
        let (a, b) = (Path::new("src"), Path::new("dst"));
        assert_eq!(t.shown.len(), 5);
        assert_eq!(t.pairs(a, b, true), [(a.join("a"), b.join("a")), (a.join("d/e"), b.join("d/e"))]);
        t.select(1, false, false);
        assert_eq!(t.pairs(b, a, false), [(b.join("c"), a.join("c"))]);
        assert!(t.pairs(a, b, true).is_empty());
        t.select(2, false, false);
        assert_eq!(t.pairs(a, b, true), [(a.join("d/e"), b.join("d/e"))]);
    }
}
