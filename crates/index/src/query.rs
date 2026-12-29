//! What people type in the search box: words, plus filters such as `ext:pdf`, `size:>10mb`,
//! `date:week`, `date:november` and `kind:image`.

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

/// What a part of a search is about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum About {
    /// The name, or the folders it is in.
    Name,
    /// The kind of file, its ending, or whether it is a file at all.
    Kind,
    Date,
    Size,
    /// What is written in it.
    Text,
    Hidden,
}

/// The parts of a search, the way they were typed. What is in quotes stays together.
pub fn parts(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let (mut from, mut quote) = (None, false);
    for (i, ch) in text.char_indices() {
        if ch == '"' {
            quote = !quote
        }
        if !ch.is_whitespace() || quote {
            from = from.or(Some(i))
        } else if let Some(a) = from.take() {
            out.push(&text[a..i])
        }
    }
    out.extend(from.map(|a| &text[a..]));
    out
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
fn size(s: &str, round_up: bool) -> Option<u64> {
    let i = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let number = &s[..i];
    let mul = match &s[i..] {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1u64 << 30,
        "t" | "tb" | "tib" => 1u64 << 40,
        _ => return None,
    };
    if let Ok(n) = number.parse::<u64>() {
        return Some(n.saturating_mul(mul));
    }
    let bytes = number.parse::<f64>().ok()? * mul as f64;
    Some(if round_up { bytes.ceil() } else { bytes } as u64)
}
fn sizes(s: &str) -> Option<(u64, u64)> {
    Some(match s {
        "empty" => (0, 0),
        "small" => (1, 1 << 20),
        "large" => (10 << 20, 1 << 30),
        "huge" => (1 << 30, u64::MAX),
        _ => {
            if let Some((a, b)) = s.split_once("..") {
                (size(a, true)?, size(b, false)?)
            } else if let Some(v) = s.strip_prefix('>') {
                size(v, false)?.checked_add(1).map_or((1, 0), |n| (n, u64::MAX))
            } else if let Some(v) = s.strip_prefix('<') {
                size(v, true)?.checked_sub(1).map_or((1, 0), |n| (0, n))
            } else {
                let v = size(s, false)?;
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
const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const WEEKDAYS: [&str; 7] = [
    "sunday",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];
/// Finds a name by all of it or by its first letters.
fn named(names: &[&str], s: &str) -> Option<usize> {
    names.iter().position(|n| s.len() > 2 && n.starts_with(s))
}
/// From the first day of a month to the first one after `many` months.
fn months(year: u16, month: u16, many: u16) -> Option<(u64, u64)> {
    let start = month.checked_sub(1).filter(|m| *m < 12)?;
    let first = |n: u16| {
        ticks(SYSTEMTIME {
            wYear: year.checked_add((start + n) / 12)?,
            wMonth: (start + n) % 12 + 1,
            wDay: 1,
            ..Default::default()
        })
    };
    Some((first(0)?, first(many)?))
}
/// A day, a month or a year, such as "2026-12-24", "2026-12", "dec", "dec 2026" and "2026".
fn calendar(key: &str, today: &SYSTEMTIME) -> Option<(u64, u64)> {
    let year = |s: &str| s.parse::<u16>().ok().filter(|_| s.len() == 4);
    let parts: Vec<_> = key.split(['-', ' ']).collect();
    match parts[..] {
        [a] => match year(a) {
            Some(y) => months(y, 1, 12),
            // The last one there was.
            None => {
                let m = named(&MONTHS, a)? as u16 + 1;
                months(today.wYear - (m > today.wMonth) as u16, m, 1)
            }
        },
        [a, b] => match (year(a), year(b)) {
            (Some(y), _) => {
                let m = named(&MONTHS, b).map(|m| m as u16 + 1).or(b.parse().ok())?;
                months(y, m, 1)
            }
            (_, Some(y)) => months(y, named(&MONTHS, a)? as u16 + 1, 1),
            _ => None,
        },
        [y, m, d] => {
            let day = ticks(SYSTEMTIME {
                wYear: year(y)?,
                wMonth: m.parse().ok()?,
                wDay: d.parse().ok()?,
                ..Default::default()
            })?;
            Some((day, day + DAY))
        }
        _ => None,
    }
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
        _ => match named(&WEEKDAYS, key) {
            // The last one there was, which can be today.
            Some(n) => {
                let day = today.checked_sub((local.wDayOfWeek as u64 + 7 - n as u64) % 7 * DAY)?;
                (day, day + DAY)
            }
            None => calendar(key, &local)?,
        },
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
    if let Some(name) = Some(name).filter(|_| word.contains('\'')).and_then(straight) {
        return contains(&name, word);
    }
    if word.contains(['*', '?']) {
        let low = String::from_utf8_lossy(name).to_lowercase();
        return wildcard(word, &low) || retry(&low, |s| wildcard(word, s));
    }
    if word.is_ascii() {
        let needle = word.as_bytes();
        return name.windows(needle.len()).any(|v| v.eq_ignore_ascii_case(needle))
            || !name.is_ascii() && without_accents(&String::from_utf8_lossy(name)).as_bytes()
                .windows(needle.len()).any(|v| v.eq_ignore_ascii_case(needle));
    }
    let low = String::from_utf8_lossy(name).to_lowercase();
    has_word(&low, word)
}

/// A name with the apostrophe from the keyboard, if it has the other one. Phones and Macs use that.
pub(crate) fn straight(name: &[u8]) -> Option<Vec<u8>> {
    let has = name.windows(3).any(|v| v == "\u{2019}".as_bytes());
    has.then(|| String::from_utf8_lossy(name).replace('\u{2019}', "'").into_bytes())
}

/// Letters and their accents as one character each. Names that come from a Mac have them apart.
fn composed(s: &str) -> String {
    normalized(s, windows::Win32::Globalization::NormalizationC)
}

fn normalized(s: &str, form: windows::Win32::Globalization::NORM_FORM) -> String {
    use windows::Win32::Globalization::NormalizeString;
    let wide: Vec<u16> = s.encode_utf16().collect();
    let mut out = vec![0; wide.len() + 8];
    let mut n = unsafe { NormalizeString(form, &wide, Some(&mut out)) };
    if n < 0 {
        out.resize((-n) as usize, 0);
        n = unsafe { NormalizeString(form, &wide, Some(&mut out)) };
    }
    if n <= 0 {
        return s.into();
    }
    String::from_utf16_lossy(&out[..n as usize])
}

fn accent(c: char) -> bool {
    ('\u{300}'..='\u{36f}').contains(&c)
}

pub fn plain(s: &str) -> String {
    let low = s.to_lowercase().replace('\u{2019}', "'");
    if !low.is_ascii() && low.contains(accent) { composed(&low) } else { low }
}

/// Only names lose accents. An accent in the query must still match.
pub fn without_accents(s: &str) -> String {
    let mut out = normalized(s, windows::Win32::Globalization::NormalizationD);
    out.retain(|c| !accent(c));
    out
}

fn retry(s: &str, matches: impl Fn(&str) -> bool) -> bool {
    !s.is_ascii() && (s.contains(accent) && matches(&composed(s)) || matches(&without_accents(s)))
}

pub fn has_word(low: &str, word: &str) -> bool {
    low.contains(word) || retry(low, |s| s.contains(word))
}

/// Each output byte points back to the whole letter, including any separate accents.
pub fn mapped(name: &str, fold: bool) -> (String, Vec<(usize, usize)>) {
    let mut offsets = vec![];
    let mut lower = String::new();
    let mut chars = name.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        while chars.next_if(|&(_, c)| accent(c)).is_some() {}
        let end = chars.peek().map_or(name.len(), |v| v.0);
        if end == start + ch.len_utf8() && (!fold || ch.is_ascii()) {
            lower.extend(if ch == '\u{2019}' { '\'' } else { ch }.to_lowercase());
        } else {
            let letter = plain(&name[start..end]);
            if fold {
                lower.push_str(&without_accents(&letter));
            } else {
                lower.push_str(&letter);
            }
        }
        offsets.resize(lower.len(), (start, end))
    }
    (lower, offsets)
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
        for original in parts(text) {
            let original = original.replace('"', "");
            if original.is_empty() {
                continue;
            }
            let word = plain(&original);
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
    /// What it is about, for one of the [`parts`] of a search.
    pub fn about(&self) -> About {
        if self.text.is_some() {
            About::Text
        } else if self.size != ANY {
            About::Size
        } else if self.modified != ANY {
            About::Date
        } else if self.hidden {
            About::Hidden
        } else if !(self.kinds.is_empty() && self.exts.is_empty()) || self.folders.is_some() {
            About::Kind
        } else {
            About::Name
        }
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
    pub fn matches_path(&self, low: &str) -> bool {
        self.path.iter().all(|s| has_word(low, s))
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
                        .any(|v| super::same_name(ext, v.as_bytes())
                            || !ext.is_ascii() && retry(&String::from_utf8_lossy(ext).to_lowercase(), |s| s == v)))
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
        let (lower, offsets) = mapped(name, false);
        let mut folded = None;
        let mut spans = vec![];
        for word in self
            .words
            .iter()
            .flat_map(|v| v.split(['*', '?']))
            .filter(|v| !v.is_empty())
        {
            let (lower, offsets) = if !name.is_ascii() && !lower.contains(word) {
                let (text, map) = folded.get_or_insert_with(|| mapped(name, true));
                (&*text, &*map)
            } else {
                (&lower, &offsets)
            };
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
    fn exact_byte_limits() {
        assert!(q("size:<1.5kb").matches(b"a", b"", 1535, 0, 0));
        assert!(q("size:<1.1kb").matches(b"a", b"", 1126, 0, 0));
        assert!(q("size:>9007199254740995").matches(b"a", b"", 9007199254740996, 0, 0));
    }

    #[test]
    fn exclusive_limits() {
        assert!(!q("size:<0").matches(b"a", b"", 0, 0, 0));
        assert!(!q("size:>18446744073709551615").matches(b"a", b"", u64::MAX, 0, 0));
    }

    #[test]
    fn accented_extension() {
        assert!(q("*.été").matches("a.ÉTÉ".as_bytes(), "ÉTÉ".as_bytes(), 2, 0, 0));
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
    #[test]
    fn names_of_months_and_days() {
        // It is a Sunday in May 2024, or already Monday in the far east.
        let range = |s: &str| q(&format!("date:{s}")).modified;
        assert_eq!(range("may"), range("2024-05"));
        assert_eq!(range("january"), range("2024-01"));
        assert_eq!(range("Dec"), range("2023-12"));
        assert_eq!(range("\"nov 2022\""), range("2022-11"));
        assert_eq!(range("2022-sept"), range("2022-09"));
        assert_eq!(range("jan..mar"), range("2024-01..2024-03"));
        assert_eq!(range("2023"), range("2023-01..2023-12"));
        let (a, b) = range("wednesday");
        assert_eq!((b - a + 1, range("week").0 <= a), (DAY, true));
        for s in ["", "m", "mo", "xyz", "2024-13", "2024-0", "2024-02-30", "24", "1-2-3-4", "may-june", "99999", "0000"] {
            assert_eq!(range(s), ANY, "{s}")
        }
    }
    #[test]
    fn taken_apart() {
        assert_eq!(parts(" a  \"b c\" text:\"d e\"f -g "), ["a", "\"b c\"", "text:\"d e\"f", "-g"]);
        assert_eq!(parts("a \"b c"), ["a", "\"b c"]);
        assert!(parts(" \t").is_empty());
        use About::*;
        for (s, about) in [("a", Name), ("-a", Name), ("in:b", Name), ("x\\y", Name), ("foo:bar", Name), ("kind:cow", Name), ("kind:image", Kind), ("*.pdf", Kind), ("is:file", Kind), ("size:>1kb", Size), ("date:may", Date), ("text:a", Text), ("is:hidden", Hidden)] {
            assert_eq!(q(s).about(), about, "{s}")
        }
    }

    #[test]
    fn either_apostrophe() {
        for typed in ["mom's", "MOM\u{2019}S", "mom's*txt", "om's l"] {
            for name in ["Mom's list.txt", "Mom\u{2019}s list.txt"] {
                assert!(q(&format!("\"{typed}\"")).matches(name.as_bytes(), b"txt", 1, 1, 0), "{typed} in {name}");
            }
            assert!(!q(typed).matches(b"Moms list.txt", b"txt", 1, 1, 0));
        }
        assert!(q("\u{e9}t\u{e9}'s").matches("\u{c9}t\u{e9}\u{2019}s".as_bytes(), b"", 1, 1, 0));
        assert!(!q("-mom's").matches("Mom\u{2019}s".as_bytes(), b"", 1, 1, 0));
        assert_eq!(q("mom's").marks("Mom\u{2019}s list"), vec![(0, 7)]);
    }

    #[test]
    fn accents_apart_or_together() {
        let (one, two) = ("caf\u{e9}.txt", "Cafe\u{301}.txt");
        for name in [one, two] {
            assert!(q("cafe").matches(name.as_bytes(), b"txt", 1, 1, 0));
            assert!(!q("-cafe").matches(name.as_bytes(), b"txt", 1, 1, 0));
            assert!(q("caf?.txt").matches(name.as_bytes(), b"txt", 1, 1, 0));
            assert_eq!(q("cafe").marks(name), [(0, name.len() - 4)]);
            assert_eq!(q("é").marks(name), [(3, name.len() - 4)]);
        }
        for (typed, name) in [("resume", "résumé"), ("uber", "Über"), ("senor", "señor"),
            ("Naive", "Naïve"), ("\"cafe resume\"", "Café résumé.txt"), ("cafe's*", "Café’s list")] {
            assert!(q(typed).matches(name.as_bytes(), b"", 1, 1, 0), "{typed}");
        }
        for (typed, name) in [("ss", "ß"), ("o", "ø"), ("ae", "æ"), ("l", "ł"), ("é", "è")] {
            assert!(!q(typed).matches(name.as_bytes(), b"", 1, 1, 0));
        }
        assert!(q("ext:ete").matches(b"", "ÉTE\u{301}".as_bytes(), 0, 0, 0));
        assert!(!q("ext:été").matches(b"", b"ete", 0, 0, 0));
        assert_eq!(q("resume").marks("🌙 re\u{301}sume\u{301}.txt"), [(5, 15)]);
        assert!(q("é").marks("cafe").is_empty());
        for typed in ["\u{e9}", "e\u{301}", "CAF\u{c9}"] {
            let q = Query::parse(typed, 0, |_| None, |_| 0);
            assert!(q.matches(one.as_bytes(), b"txt", 1, 1, 0), "{typed}");
            assert!(q.matches(two.as_bytes(), b"txt", 1, 1, 0), "{typed}");
            assert!(!q.matches(b"cafe.txt", b"txt", 1, 1, 0));
        }
    }
}
