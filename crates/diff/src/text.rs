use super::*;
use std::{borrow::Cow, collections::HashMap, sync::atomic::Ordering::Relaxed};

fn check(stop: &AtomicBool) -> Option<()> {
    (!stop.load(Relaxed)).then_some(())
}
fn split<'a>(text: &'a str, stop: &AtomicBool) -> Option<Vec<&'a str>> {
    let mut lines = Vec::new();
    let mut start = 0;
    let b = text.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if i % 16384 == 0 {
            check(stop)?
        }
        if c == b'\r' || c == b'\n' {
            if i >= start {
                lines.push(&text[start..i])
            }
            start = i + 1 + usize::from(c == b'\r' && b.get(i + 1) == Some(&b'\n'));
        }
    }
    if start < b.len() {
        lines.push(&text[start..])
    }
    Some(lines)
}
/// Split CRLF, LF and CR, without inventing a line after the last terminator.
pub fn lines(text: &str) -> Vec<&str> {
    split(text, &AtomicBool::new(false)).unwrap_or_default()
}

#[derive(Clone, Copy)]
struct Line<'a> {
    s: &'a str,
    no: u32,
    id: u32,
}
fn index<'a>(
    src: &'a str,
    ignore: Ignore,
    ids: &mut HashMap<Cow<'a, str>, u32>,
    stop: &AtomicBool,
) -> Option<(Vec<Line<'a>>, usize)> {
    let lines = split(src, stop)?;
    let n = lines.len();
    let mut list = Vec::with_capacity(n);
    for (i, s) in lines.into_iter().enumerate() {
        check(stop)?;
        if ignore.blank_lines && s.trim_matches([' ', '\t']).is_empty() {
            continue;
        }
        let key = if ignore.space || ignore.case {
            let mut out = String::with_capacity(s.len());
            for (j, c) in s.char_indices() {
                if j & 4095 == 0 {
                    check(stop)?
                }
                if ignore.space && matches!(c, ' ' | '\t') {
                    continue;
                }
                if ignore.case {
                    out.extend(c.to_lowercase())
                } else {
                    out.push(c)
                }
            }
            Cow::Owned(out)
        } else {
            Cow::Borrowed(s)
        };
        let next = ids.len() as u32;
        let id = *ids.entry(key).or_insert(next);
        list.push(Line {
            s,
            no: i as u32,
            id,
        });
    }
    Some((list, n))
}

type Pairs = Vec<(usize, usize)>;
// Unique lines in increasing order make stable anchors even around repeated braces and blank lines.
fn anchors(a: &[u32], b: &[u32], count: usize, stop: &AtomicBool) -> Option<Pairs> {
    let mut pos = vec![(0u32, 0u32); count];
    for (list, right) in [(a, false), (b, true)] {
        for (i, &id) in list.iter().enumerate() {
            if i % 1024 == 0 {
                check(stop)?
            }
            let pair = &mut pos[id as usize];
            let slot = if right { &mut pair.1 } else { &mut pair.0 };
            *slot = if *slot == 0 { i as u32 + 1 } else { u32::MAX }
        }
    }
    let mut tails: Vec<usize> = Vec::new();
    let mut back = vec![None; a.len()];
    let right = |i: usize| pos[a[i] as usize].1;
    for (i, &id) in a.iter().enumerate() {
        if i % 1024 == 0 {
            check(stop)?
        }
        let (x, y) = pos[id as usize];
        if x == u32::MAX || y == u32::MAX || y == 0 {
            continue;
        }
        let j = tails.partition_point(|&t| right(t) < y);
        if j > 0 {
            back[i] = Some(tails[j - 1])
        }
        if j == tails.len() {
            tails.push(i)
        } else {
            tails[j] = i
        }
    }
    let mut chain = Vec::with_capacity(tails.len());
    let mut cur = tails.last().copied();
    while let Some(i) = cur {
        chain.push((i, right(i) as usize - 1));
        cur = back[i]
    }
    chain.reverse();
    Some(chain)
}

// Meet forward and backward edit fronts in the middle, retaining just two diagonals per distance.
// Unrelated inputs have no cheap edit script. Bound the search before it goes quadratic.
fn bisect<T: Eq>(
    a: &[T],
    b: &[T],
    budget: &mut usize,
    stop: &AtomicBool,
) -> Option<Option<(usize, usize)>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let delta = n - m;
    let limit = ((n + m + 1) / 2).min(768);
    if delta.abs() > limit * 2 {
        return Some(None);
    }
    let offset = limit + 1;
    let mut f = vec![-1; (2 * limit + 3) as usize];
    let mut r = f.clone();
    f[(offset + 1) as usize] = 0;
    r[(offset + 1) as usize] = 0;
    for d in 0..=limit {
        check(stop)?;
        for reverse in [false, true] {
            let (front, other) = if reverse { (&mut r, &f) } else { (&mut f, &r) };
            for k in (-d..=d).step_by(2) {
                if *budget == 0 {
                    return Some(None);
                }
                *budget -= 1;
                let slot = (offset + k) as usize;
                let mut x = if k == -d || (k != d && front[slot - 1] < front[slot + 1]) {
                    front[slot + 1]
                } else {
                    front[slot - 1] + 1
                };
                let mut y = x - k;
                if x < 0 || y < 0 || x > n || y > m {
                    front[slot] = -1;
                    continue;
                }
                while x < n && y < m {
                    let (i, j) = if reverse {
                        (n - 1 - x, m - 1 - y)
                    } else {
                        (x, y)
                    };
                    if a[i as usize] != b[j as usize] {
                        break;
                    }
                    if x % 4096 == 0 {
                        check(stop)?
                    }
                    x += 1;
                    y += 1;
                }
                front[slot] = x;
                let k2 = delta - k;
                if (delta % 2 == 0) == reverse && k2.abs() <= d {
                    let from_end = other[(offset + k2) as usize];
                    if from_end >= 0 && x + from_end >= n {
                        let (i, j) = if reverse { (n - x, m - y) } else { (x, y) };
                        return Some(Some((i as usize, j as usize)));
                    }
                }
            }
        }
    }
    Some(None)
}

struct Matches<'a> {
    stop: &'a AtomicBool,
    budget: usize,
    pairs: Pairs,
}
impl Matches<'_> {
    fn find<T: Eq>(&mut self, a: &[T], b: &[T], x: usize, y: usize, depth: usize) -> Option<()> {
        check(self.stop)?;
        let (mut l, mut i, mut j) = (0, a.len(), b.len());
        while l < i && l < j && a[l] == b[l] {
            if l % 4096 == 0 {
                check(self.stop)?
            }
            self.pairs.push((x + l, y + l));
            l += 1;
        }
        while i > l && j > l && a[i - 1] == b[j - 1] {
            if i % 4096 == 0 {
                check(self.stop)?
            }
            i -= 1;
            j -= 1;
        }
        if i > l && j > l && depth < 48 {
            if let Some((u, v)) = bisect(&a[l..i], &b[l..j], &mut self.budget, self.stop)? {
                if u + v > 0 && (u + l < i || v + l < j) {
                    self.find(&a[l..l + u], &b[l..l + v], x + l, y + l, depth + 1)?;
                    self.find(&a[l + u..i], &b[l + v..j], x + l + u, y + l + v, depth + 1)?;
                }
            }
        }
        for k in 0..a.len() - i {
            self.pairs.push((x + i + k, y + j + k))
        }
        Some(())
    }
}

fn equal_pairs(a: &[u32], b: &[u32], count: usize, stop: &AtomicBool) -> Option<Pairs> {
    let mut found = Matches {
        stop,
        budget: 2_000_000,
        pairs: Vec::new(),
    };
    let mut l = 0;
    while l < a.len().min(b.len()) && a[l] == b[l] {
        found.pairs.push((l, l));
        l += 1;
    }
    let (mut i, mut j) = (a.len(), b.len());
    while i > l && j > l && a[i - 1] == b[j - 1] {
        i -= 1;
        j -= 1
    }
    let chain = if (i - l).min(j - l) >= 16 {
        anchors(&a[l..i], &b[l..j], count, stop)?
    } else {
        Vec::new()
    };
    let (mut x, mut y) = (l, l);
    for (u, v) in chain {
        let (u, v) = (u + l, v + l);
        found.find(&a[x..u], &b[y..v], x, y, 0)?;
        found.pairs.push((u, v));
        x = u + 1;
        y = v + 1;
    }
    found.find(&a[x..i], &b[y..j], x, y, 0)?;
    found.pairs.extend((i..a.len()).zip(j..b.len()));
    Some(found.pairs)
}

// Scores based on shared character subsequences avoid pairing every changed line with an insertion.
fn score(a: &str, b: &str) -> u32 {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let mut left = a.chars().take(97).collect::<Vec<_>>();
    let mut right = b.chars().take(97).collect::<Vec<_>>();
    if left.len() == 97 || right.len() == 97 {
        left.truncate(48);
        right.truncate(48);
        left.extend(a.chars().rev().take(48));
        right.extend(b.chars().rev().take(48));
    }
    let mut best = [0u32; 97];
    for c in &left {
        let mut prev = 0;
        for (i, d) in right.iter().enumerate() {
            let old = best[i + 1];
            best[i + 1] = if c == d { prev + 1 } else { old.max(best[i]) };
            prev = old;
        }
    }
    let ratio = 200 * best[right.len()] / (left.len() + right.len()) as u32;
    ratio.saturating_sub(29)
}

fn pair(a: &[Line<'_>], b: &[Line<'_>], stop: &AtomicBool, budget: &mut usize) -> Option<Pairs> {
    if a.is_empty() || b.is_empty() {
        return Some(Vec::new());
    }
    if a.len() == 1 && b.len() == 1 {
        return Some(vec![(0, 0)]);
    }
    let cells = a.len().saturating_mul(b.len());
    if cells > 32768 || cells > *budget {
        let mut pairs = Vec::new();
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            if i % 256 == 0 {
                check(stop)?
            }
            if *budget == 0 {
                break;
            }
            let weight = 1 + (x.s.len().min(96) * y.s.len().min(96)) / 256;
            *budget = budget.saturating_sub(weight);
            if score(x.s, y.s) > 0 {
                pairs.push((i, i))
            }
        }
        return Some(pairs);
    }
    *budget -= cells;
    let w = b.len() + 1;
    let mut dp = vec![0u32; w * (a.len() + 1)];
    for (i, x) in a.iter().enumerate() {
        for (j, y) in b.iter().enumerate() {
            if j % 64 == 0 {
                check(stop)?
            }
            let k = (i + 1) * w + j + 1;
            dp[k] = dp[k - 1]
                .max(dp[k - w])
                .max(dp[k - w - 1] + score(x.s, y.s));
        }
    }
    let (mut i, mut j) = (a.len(), b.len());
    let mut pairs = Vec::new();
    while i > 0 && j > 0 {
        let k = i * w + j;
        if dp[k] == dp[k - w] {
            i -= 1
        } else if dp[k] == dp[k - 1] {
            j -= 1
        } else {
            i -= 1;
            j -= 1;
            pairs.push((i, j))
        }
    }
    pairs.reverse();
    Some(pairs)
}

fn highlights(a: &str, b: &str, row: &mut Row, stop: &AtomicBool) -> Option<()> {
    if a.len().max(b.len()) > 65536 {
        return Some(());
    }
    let left: Vec<_> = a.chars().collect();
    let right: Vec<_> = b.chars().collect();
    let mut m = Matches {
        stop,
        budget: 16000,
        pairs: Vec::new(),
    };
    m.find(&left, &right, 0, 0, 0)?;
    if 6 * m.pairs.len() < left.len() + right.len() {
        return Some(());
    }
    let gaps = |s: &str, right_side: bool| {
        let offsets: Vec<_> = s
            .char_indices()
            .map(|(i, _)| i as u32)
            .chain([s.len() as u32])
            .collect();
        let mut ranges: Vec<Range<u32>> = Vec::new();
        let mut start = 0;
        let mut previous = 0;
        for i in m
            .pairs
            .iter()
            .map(|&(x, y)| if right_side { y } else { x })
            .chain([offsets.len() - 1])
        {
            if i > start {
                if let Some(last) = ranges.last_mut().filter(|_| start - previous <= 1) {
                    last.end = offsets[i]
                } else {
                    ranges.push(offsets[start]..offsets[i])
                }
                previous = i;
            }
            start = i + 1;
        }
        ranges
    };
    row.left_parts = gaps(a, false);
    row.right_parts = gaps(b, true);
    Some(())
}

#[derive(Default)]
struct Output {
    result: Text,
    x: u32,
    y: u32,
}
impl Output {
    fn push(&mut self, row: Row) {
        if !row.same {
            match (row.left, row.right) {
                (Some(_), Some(_)) => self.result.changed += 1,
                (Some(_), None) => self.result.removed += 1,
                _ => self.result.added += 1,
            }
        }
        if let Some(i) = row.left {
            self.x = i + 1
        }
        if let Some(i) = row.right {
            self.y = i + 1
        }
        self.result.rows.push(row)
    }
    fn blanks(&mut self, x: u32, y: u32, stop: &AtomicBool) -> Option<()> {
        while self.x < x || self.y < y {
            check(stop)?;
            self.push(Row {
                left: (self.x < x).then_some(self.x),
                right: (self.y < y).then_some(self.y),
                same: true,
                ..Row::default()
            });
        }
        Some(())
    }
    fn emit(&mut self, a: Option<Line<'_>>, b: Option<Line<'_>>, stop: &AtomicBool) -> Option<()> {
        check(stop)?;
        let left = a.map(|l| l.no);
        let right = b.map(|l| l.no);
        self.blanks(left.unwrap_or(self.x), right.unwrap_or(self.y), stop)?;
        let mut row = Row {
            left,
            right,
            ..Row::default()
        };
        if let (Some(x), Some(y)) = (a, b) {
            row.same = x.id == y.id;
            if !row.same {
                highlights(x.s, y.s, &mut row, stop)?
            }
        }
        self.push(row);
        Some(())
    }
}

/// Compare lines and retain the original line numbers even when a rule ignores a change.
pub fn text(left: &str, right: &str, ignore: Ignore, stop: &AtomicBool) -> Option<Text> {
    check(stop)?;
    let mut ids = HashMap::new();
    let (a, n) = index(left, ignore, &mut ids, stop)?;
    let (b, m) = index(right, ignore, &mut ids, stop)?;
    let count = ids.len();
    drop(ids);
    let keys = |l: &[Line<'_>]| l.iter().map(|line| line.id).collect::<Vec<_>>();
    let equal = equal_pairs(&keys(&a), &keys(&b), count, stop)?;
    let mut out = Output::default();
    out.result.rows.reserve(n.max(m));
    let (mut x, mut y) = (0, 0);
    let mut budget = 100_000;
    for (i, j) in equal.into_iter().chain([(a.len(), b.len())]) {
        let (start, end) = (x, y);
        let pairs = pair(&a[x..i], &b[y..j], stop, &mut budget)?;
        for (u, v) in pairs
            .into_iter()
            .map(|(p, q)| (p + start, q + end))
            .chain([(i, j)])
        {
            while x < u {
                out.emit(Some(a[x]), None, stop)?;
                x += 1
            }
            while y < v {
                out.emit(None, Some(b[y]), stop)?;
                y += 1
            }
            if u < a.len() && v < b.len() {
                out.emit(Some(a[u]), Some(b[v]), stop)?;
                x += 1;
                y += 1
            }
        }
    }
    out.blanks(n as u32, m as u32, stop)?;
    check(stop)?;
    Some(out.result)
}
