//! What people type in the search box: words, plus filters such as `ext:pdf`, `size:>10mb`,
//! `date:week` and `kind:image`.

use std::path::PathBuf;

/// Which kind of file an extension (without its dot, any case) means, as a number the app picks.
/// 0 is a folder.
pub type KindOf = fn(&[u8]) -> u8;

#[derive(Clone)]
pub struct Query {
    /// All of these must be in the name, in any order. Lower case.
    pub words: Vec<String>,
    /// None of these may be in the name. Typed as `-word`.
    pub not: Vec<String>,
    /// At least one of these must match, when there are any. `*.pdf` lands here too.
    pub exts: Vec<String>,
    pub kinds: Vec<u8>,
    pub kind_of: Option<KindOf>,
    /// These must be somewhere in the path. Typed as `in:work`, or as `work\report`.
    pub path: Vec<String>,
    /// Smallest and largest size, both included.
    pub size: (u64, u64),
    /// Earliest and latest time in FILETIME ticks, both included.
    pub modified: (u64, u64),
    pub folders: Option<bool>,
    pub hidden: bool,
    /// Only look below this folder.
    pub within: Option<PathBuf>,
    /// Text to look for inside files, from `text:invoice` or `text:"two words"`. The index can't
    /// answer this part: the caller reads the files.
    pub text: Option<String>,
}

use windows::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::Time::*,
};
const DAY: u64 = 86400 * 10_000_000;
const ANY: (u64, u64) = (0, u64::MAX);
impl Default for Query {
    fn default() -> Self {
        Self {
            words: vec![],
            not: vec![],
            exts: vec![],
            kinds: vec![],
            kind_of: None,
            path: vec![],
            size: ANY,
            modified: ANY,
            folders: None,
            hidden: false,
            within: None,
            text: None,
        }
    }
}
fn size(s: &str) -> Option<u64> {
    let i = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let v = s[..i].parse::<f64>().ok()?;
    let mul = match &s[i..] {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1u64 << 30,
        "t" | "tb" | "tib" => 1u64 << 40,
        _ => return None,
    };
    Some((v * mul as f64) as u64)
}
fn sizes(s: &str) -> Option<(u64, u64)> {
    Some(match s {
        "empty" => (0, 0),
        "small" => (1, 1 << 20),
        "large" => (10 << 20, 1 << 30),
        "huge" => (1 << 30, u64::MAX),
        _ => {
            if let Some((a, b)) = s.split_once("..") {
                (size(a)?, size(b)?)
            } else if let Some(v) = s.strip_prefix('>') {
                (size(v)?.saturating_add(1), u64::MAX)
            } else if let Some(v) = s.strip_prefix('<') {
                (0, size(v)?.saturating_sub(1))
            } else {
                let v = size(s)?;
                (v, v)
            }
        }
    })
}
fn date(t: u64) -> Option<SYSTEMTIME> {
    let ft = FILETIME {
        dwLowDateTime: t as u32,
        dwHighDateTime: (t >> 32) as u32,
    };
    let mut out = SYSTEMTIME::default();
    unsafe { FileTimeToSystemTime(&ft, &mut out).ok()? }
    Some(out)
}
fn ticks(t: SYSTEMTIME) -> Option<u64> {
    let mut ft = FILETIME::default();
    unsafe { SystemTimeToFileTime(&t, &mut ft).ok()? }
    Some((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64)
}
fn utc(t: u64) -> Option<u64> {
    let mut out = SYSTEMTIME::default();
    unsafe { TzSpecificLocalTimeToSystemTimeEx(None, &date(t)?, &mut out).ok()? }
    ticks(out)
}
fn dates(s: &str, now: u64) -> Option<(u64, u64)> {
    if let Some((a, b)) = s.split_once("..") {
        if b.contains("..") {
            return None;
        }
        return Some((dates(a, now)?.0, dates(b, now)?.1));
    }
    let op = s.as_bytes().first().copied()?;
    let key = if matches!(op, b'<' | b'>') {
        &s[1..]
    } else {
        s
    };
    if let Some(n) = key.strip_suffix('d').and_then(|v| v.parse::<u64>().ok()) {
        let at = now.saturating_sub(n.checked_mul(DAY)?);
        return Some(if op == b'>' { (0, at) } else { (at, now) });
    }
    let mut local = SYSTEMTIME::default();
    unsafe { SystemTimeToTzSpecificLocalTimeEx(None, &date(now)?, &mut local).ok()? }
    let today = ticks(local)? / DAY * DAY;
    let (a, b) = match key {
        "today" => (today, today + DAY),
        "yesterday" => (today.checked_sub(DAY)?, today),
        "week" => (today.saturating_sub(6 * DAY), today + DAY),
        "month" => (today.saturating_sub(29 * DAY), today + DAY),
        "year" => (today.saturating_sub(364 * DAY), today + DAY),
        _ => {
            let parts: Vec<_> = key.split('-').collect();
            if parts.len() > 3 || parts[0].len() != 4 {
                return None;
            }
            let mut start = SYSTEMTIME {
                wYear: parts[0].parse().ok()?,
                wMonth: parts.get(1).unwrap_or(&"1").parse().ok()?,
                wDay: parts.get(2).unwrap_or(&"1").parse().ok()?,
                ..Default::default()
            };
            let a = ticks(start)?;
            let b = if parts.len() == 3 {
                a + DAY
            } else {
                if parts.len() == 1 || start.wMonth == 12 {
                    start.wYear += 1;
                    start.wMonth = 1
                } else {
                    start.wMonth += 1
                }
                ticks(start)?
            };
            (a, b)
        }
    };
    let lo = utc(a)?;
    let hi = utc(b)?.checked_sub(1)?;
    Some(match op {
        b'>' => (hi + 1, u64::MAX),
        b'<' => (0, lo.saturating_sub(1)),
        _ => (lo, hi),
    })
}
fn wildcard(pat: &str, s: &str) -> bool {
    let pat: Vec<_> = pat.chars().collect();
    let s: Vec<_> = s.chars().collect();
    let (mut a, mut b) = (0, 0);
    let mut star = None;
    while b < s.len() {
        if pat.get(a) == Some(&'*') {
            a += 1;
            star = Some((a, b))
        } else if pat.get(a).is_some_and(|v| *v == '?' || *v == s[b]) {
            a += 1;
            b += 1
        } else if let Some((p, q)) = star {
            a = p;
            b = q + 1;
            star = Some((p, b))
        } else {
            return false;
        }
    }
    pat[a..].iter().all(|v| *v == '*')
}
pub(crate) fn contains(name: &[u8], word: &str) -> bool {
    if word.is_empty() {
        return true;
    }
    if word.contains(['*', '?']) {
        return wildcard(word, &String::from_utf8_lossy(name).to_lowercase());
    }
    if word.is_ascii() {
        let needle = word.as_bytes();
        return name
            .windows(needle.len())
            .any(|v| v.eq_ignore_ascii_case(needle));
    }
    String::from_utf8_lossy(name).to_lowercase().contains(word)
}
impl Query {
    pub fn parse(
        text: &str,
        now: u64,
        kinds: fn(&str) -> Option<&'static [u8]>,
        kind_of: KindOf,
    ) -> Self {
        let mut query = Self {
            kind_of: Some(kind_of),
            ..Default::default()
        };
        let mut token = String::new();
        let mut quote = false;
        let mut tokens = vec![];
        for ch in text.chars() {
            if ch == '"' {
                quote = !quote
            } else if ch.is_whitespace() && !quote {
                if !token.is_empty() {
                    tokens.push(std::mem::take(&mut token))
                }
            } else {
                token.push(ch)
            }
        }
        if !token.is_empty() {
            tokens.push(token)
        }
        for original in tokens {
            let word = original.to_lowercase();
            if let Some((key, value)) = word.split_once(':') {
                match key {
                    "ext" => {
                        query.exts.extend(
                            value
                                .split(',')
                                .map(|v| v.trim_start_matches('.'))
                                .filter(|v| !v.is_empty())
                                .map(str::to_owned),
                        );
                        continue;
                    }
                    "is" => match value {
                        "file" => {
                            query.folders = Some(false);
                            continue;
                        }
                        "folder" => {
                            query.folders = Some(true);
                            continue;
                        }
                        "hidden" => {
                            query.hidden = true;
                            continue;
                        }
                        _ => {}
                    },
                    "kind" | "type" => {
                        if let Some(set) = kinds(value) {
                            query.kinds.extend(set);
                            continue;
                        }
                    }
                    "size" => {
                        if let Some(range) = sizes(value) {
                            query.size = range;
                            continue;
                        }
                    }
                    "date" | "modified" => {
                        if let Some(range) = dates(value, now) {
                            query.modified = range;
                            continue;
                        }
                    }
                    "in" => {
                        if !value.is_empty() {
                            query.path.push(value.replace('/', "\\"))
                        }
                        continue;
                    }
                    "text" => {
                        if !value.is_empty() {
                            query.text = original.split_once(':').map(|v| v.1.into())
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            if let Some(v) = word
                .strip_prefix("*.")
                .filter(|s| !s.is_empty() && !s.contains(['*', '?', '.']))
            {
                query.exts.push(v.into())
            } else if let Some(v) = word.strip_prefix('-').filter(|v| !v.is_empty()) {
                query.not.push(v.into())
            } else if let Some((folder, name)) = word.rsplit_once('\\') {
                if !folder.is_empty() {
                    query.path.push(folder.into())
                }
                if !name.is_empty() {
                    query.words.push(name.into())
                }
            } else {
                query.words.push(word)
            }
        }
        query
    }
    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.is_plain()
    }
    pub fn is_plain(&self) -> bool {
        self.not.is_empty()
            && self.exts.is_empty()
            && self.kinds.is_empty()
            && self.path.is_empty()
            && self.size == ANY
            && self.modified == ANY
            && self.folders.is_none()
            && !self.hidden
            && self.within.is_none()
            && self.text.is_none()
    }
    pub fn matches(&self, name: &[u8], ext: &[u8], size: u64, modified: u64, attrs: u32) -> bool {
        let dir = attrs & 16 != 0;
        self.folders.is_none_or(|v| v == dir)
            && (!self.hidden || attrs & 2 != 0)
            && size >= self.size.0
            && size <= self.size.1
            && modified >= self.modified.0
            && modified <= self.modified.1
            && (self.exts.is_empty()
                || !dir
                    && self
                        .exts
                        .iter()
                        .any(|v| ext.eq_ignore_ascii_case(v.as_bytes())))
            && (self.kinds.is_empty()
                || self.kinds.contains(&if dir {
                    0
                } else {
                    self.kind_of.map_or(255, |f| f(ext))
                }))
            && self.words.iter().all(|v| contains(name, v))
            && !self.not.iter().any(|v| contains(name, v))
    }
    pub fn marks(&self, name: &str) -> Vec<(usize, usize)> {
        let mut offsets = vec![];
        let mut lower = String::new();
        for (start, ch) in name.char_indices() {
            for v in ch.to_lowercase() {
                lower.push(v);
                offsets.resize(lower.len(), (start, start + ch.len_utf8()))
            }
        }
        let mut spans = vec![];
        for word in self
            .words
            .iter()
            .flat_map(|v| v.split(['*', '?']))
            .filter(|v| !v.is_empty())
        {
            for (at, _) in lower.match_indices(word) {
                spans.push((offsets[at].0, offsets[at + word.len() - 1].1))
            }
        }
        spans.sort_unstable();
        let mut result: Vec<(usize, usize)> = vec![];
        for (start, end) in spans {
            if let Some(last) = result.last_mut().filter(|v| v.1 > start) {
                last.1 = last.1.max(end)
            } else {
                result.push((start, end))
            }
        }
        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn q(s: &str) -> Query {
        Query::parse(
            s,
            133600000000000000,
            |v| if v == "image" { Some(&[1]) } else { None },
            |_| 1,
        )
    }
    #[test]
    fn filters() {
        for (s, want) in [
            ("*.pdf", true),
            ("ext:pdf,docx is:file", true),
            ("is:hidden", false),
            ("is:folder", false),
            ("size:1mb..5mb", true),
            ("size:>10mb", false),
            ("kind:image", true),
            ("foo:bar", false),
            ("R*p??t.pdf", true),
            ("rep -ort", false),
            ("date:2024", true),
            ("date:2021-12", false),
            ("modified:<7d", true),
        ] {
            assert_eq!(
                q(s).matches(b"Report.pdf", b"PDF", 2 << 20, 133600000000000000, 0),
                want,
                "{s}"
            )
        }
        assert_eq!(q("text:\"two Words\"").text.as_deref(), Some("two Words"));
        assert_eq!(q("\"two words\" work\\name").words, ["two words", "name"]);
        assert_eq!(q("ÉT té").marks("été"), vec![(0, 5)]);
        assert_eq!(q("i").marks("İ"), vec![(0, 2)]);
        for s in [
            "week",
            "month",
            "year",
            "today",
            "yesterday",
            "2024-02-29",
            "2023..2024",
            ">2024-01-01",
        ] {
            assert_ne!(q(&format!("date:{s}")).modified, ANY)
        }
    }
}
