use super::*;
use regex_lite::Captures;
use std::fmt::Write;

pub struct Context<'a> {
    pub file: &'a File,
    pub details: &'a dyn Details,
    pub index: usize,
    pub stem: &'a str,
    pub ext: &'a str,
    pub number: i128,
    pub width: usize,
    /// The first detail that this file turned out not to have.
    pub missing: Cell<Option<Detail>>,
}
pub struct Pattern<'a> {
    parts: Vec<Piece<'a>>,
    pub extension: bool,
}
enum Piece<'a> {
    Literal(&'a str),
    Group(&'a str),
    Value(&'a str, Option<&'a str>, Vec<&'a str>),
}
fn detail(key: &str) -> Option<Detail> {
    use Detail::*;
    Some(match key {
        "taken" => Taken,
        "camera" => Camera,
        "width" => Width,
        "height" => Height,
        "title" => Title,
        "artist" => Artist,
        "album" => Album,
        "track" => Track,
        "length" => Length,
        "author" => Author,
        _ => return None,
    })
}
fn distance(a: &str, b: &str) -> usize {
    let mut row: Vec<_> = (0..=b.len()).collect();
    for (i, c) in a.chars().take(64).enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, d) in b.chars().enumerate() {
            let old = row[j + 1];
            row[j + 1] = (prev + usize::from(c != d)).min(old.min(row[j]) + 1);
            prev = old
        }
    }
    row[b.len()]
}
fn closest(word: &str) -> &'static str {
    TOKENS
        .iter()
        .map(|(s, _)| &s[1..s.len() - 1])
        .filter(|s| !s.contains(['|', ':']))
        .min_by_key(|s| distance(word, s))
        .unwrap_or("name")
}
fn positive(s: &str) -> Option<usize> {
    s.parse::<usize>().ok().filter(|&i| i > 0)
}
fn bounds(s: &str) -> Option<(Option<usize>, Option<usize>)> {
    let (a, b) = s.split_once('-')?;
    let a = if a.is_empty() {
        None
    } else {
        Some(positive(a)?)
    };
    let b = if b.is_empty() {
        None
    } else {
        Some(positive(b)?)
    };
    if a.is_none() && b.is_none() || a.zip(b).is_some_and(|(l, r)| l > r) {
        return None;
    }
    Some((a, b))
}
impl<'a> Pattern<'a> {
    pub fn parse(s: &'a str, field: Field, groups: bool) -> Result<Self, Bad> {
        let mut parts = Vec::new();
        let mut extension = false;
        let mut at = 0;
        while at < s.len() {
            let tail = &s[at..];
            let err = |why: String| Bad { field, at, why };
            if tail.starts_with("{{") || tail.starts_with("}}") || groups && tail.starts_with("$$")
            {
                parts.push(Piece::Literal(&tail[..1]));
                at += 2;
            } else if groups && tail.starts_with('$') {
                let n = if tail.starts_with("${") {
                    tail.find('}')
                        .ok_or_else(|| err("Close the group name with }.".into()))?
                        + 1
                } else {
                    1 + tail[1..].bytes().take_while(|c| c.is_ascii_digit()).count()
                };
                parts.push(Piece::Group(&tail[..n]));
                at += n;
            } else if let Some(rest) = tail.strip_prefix('{') {
                let Some(n) = rest.find('}') else {
                    let hint = closest(rest.split([':', '|']).next().unwrap_or_default());
                    return Err(err(format!("Missing closing brace. Try {{{hint}}}.")));
                };
                let mut it = rest[..n].split('|');
                let raw = it.next().unwrap_or_default();
                let (key, format) = raw
                    .split_once(':')
                    .map_or((raw, None), |(k, f)| (k, Some(f)));
                let valid = match key {
                    "name" => format.is_none_or(|f| bounds(f).is_some()),
                    "n" | "track" => format.is_none_or(|f| positive(f).is_some_and(|v| v <= 255)),
                    "date" | "taken" | "created" | "today" => {
                        format.is_none_or(|f| !f.is_empty() && !f.contains('{'))
                    }
                    "folder" | "ext" | "size" => format.is_none(),
                    _ => detail(key).is_some() && format.is_none(),
                };
                if !valid {
                    return Err(err(format!(
                        "Check this token. Did you mean {{{}}}?",
                        closest(key)
                    )));
                }
                let filters = it.collect::<Vec<_>>();
                if filters
                    .iter()
                    .any(|f| !matches!(*f, "upper" | "lower" | "title" | "sentence" | "trim"))
                {
                    return Err(err(
                        "Use upper, lower, title, sentence or trim after the bar.".into(),
                    ));
                }
                extension |= key == "ext";
                parts.push(Piece::Value(key, format, filters));
                at += n + 2;
            } else if tail.starts_with('}') {
                return Err(err(
                    "Missing opening brace. Use }} for a literal brace.".into()
                ));
            } else {
                let n = tail
                    .find(|c| c == '{' || c == '}' || groups && c == '$')
                    .unwrap_or(tail.len());
                parts.push(Piece::Literal(&tail[..n]));
                at += n;
            }
        }
        Ok(Self { parts, extension })
    }
    pub fn details(&self) -> impl Iterator<Item = Detail> + '_ {
        self.parts.iter().filter_map(|part| {
            if let Piece::Value(key, ..) = part {
                detail(key)
            } else {
                None
            }
        })
    }
    pub fn uses(&self, name: &str) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, Piece::Value(key, ..) if *key == name))
    }
    pub fn render(&self, ctx: &Context<'_>, cap: Option<&Captures<'_>>) -> String {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                Piece::Literal(v) => out.push_str(v),
                Piece::Group(g) => {
                    if let Some(c) = cap {
                        c.expand(g, &mut out)
                    }
                }
                Piece::Value(key, format, filters) => {
                    let mut value = ctx.value(key, *format);
                    for &f in filters {
                        value = match f {
                            "trim" => value.trim().to_owned(),
                            "title" => casing(&value, Case::Title),
                            "sentence" => casing(&value, Case::Sentence),
                            "upper" => value.to_uppercase(),
                            _ => value.to_lowercase(),
                        }
                    }
                    out.push_str(&value)
                }
            }
        }
        out
    }
}

fn size(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    for unit in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        value /= 1000.;
        if value < 1000. {
            return format!("{value:.1} {unit}");
        }
    }
    String::new()
}
impl Context<'_> {
    fn value(&self, key: &str, format: Option<&str>) -> String {
        match key {
            "name" => {
                if let Some((a, b)) = format.and_then(bounds) {
                    let from = match a {
                        Some(n) => n - 1,
                        None => self.stem.chars().count().saturating_sub(b.unwrap_or(0)),
                    };
                    return self
                        .stem
                        .chars()
                        .skip(from)
                        .take(if a.is_some() {
                            b.unwrap_or(usize::MAX).saturating_sub(from)
                        } else {
                            usize::MAX
                        })
                        .collect();
                }
                self.stem.to_owned()
            }
            "ext" => self.ext.to_owned(),
            "folder" => self
                .file
                .path
                .parent()
                .and_then(Path::file_name)
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            "n" => {
                let width = format.and_then(positive).unwrap_or(self.width);
                format!(
                    "{}{:0width$}",
                    if self.number < 0 { "-" } else { "" },
                    self.number.unsigned_abs()
                )
            }
            "date" | "created" | "taken" | "today" => {
                let d = match key {
                    "today" => self.details.today(),
                    "created" => self.file.created,
                    "taken" => self.details.taken(self.index).unwrap_or(self.file.modified),
                    _ => self.file.modified,
                };
                date(d, format.unwrap_or("yyyy-mm-dd"))
            }
            "size" => size(self.file.size),
            _ => {
                let Some(what) = detail(key) else {
                    return String::new();
                };
                let text = self.details.text(self.index, what).unwrap_or_default();
                if text.trim().is_empty() {
                    self.missing.set(self.missing.get().or(Some(what)));
                    return String::new();
                }
                if key == "track" {
                    if let Some(width) = format.and_then(positive) {
                        return format!("{text:0>width$}").replace(invalid, "-");
                    }
                }
                text.replace(invalid, "-")
            }
        }
    }
}
fn invalid(c: char) -> bool {
    c < ' ' || r#"<>:"/\|?*"#.contains(c)
}
fn date(d: Date, mut fmt: &str) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    if d.year == 0 || !(1..=12).contains(&d.month) || !(1..=31).contains(&d.day) {
        return String::new();
    }
    let month = d.month as usize - 1;
    let y = d.year as usize - usize::from(month < 2);
    let weekday = (y + y / 4 - y / 100
        + y / 400
        + [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4][month]
        + d.day as usize)
        % 7;
    let mut out = String::new();
    while !fmt.is_empty() {
        let Some(part) = [
            "yyyy", "yy", "mmmm", "mmm", "mm", "m", "dddd", "ddd", "dd", "d", "hh", "h", "nn", "ss",
        ]
        .into_iter()
        .find(|p| fmt.starts_with(p)) else {
            if let Some(c) = fmt.chars().next() {
                out.push(c);
                fmt = &fmt[c.len_utf8()..]
            }
            continue;
        };
        fmt = &fmt[part.len()..];
        match part {
            "mmmm" => out.push_str(MONTHS[month]),
            "mmm" => out.push_str(&MONTHS[month][..3]),
            "dddd" => out.push_str(DAYS[weekday]),
            "ddd" => out.push_str(&DAYS[weekday][..3]),
            _ => {
                let value = match part {
                    "yyyy" => d.year,
                    "yy" => d.year % 100,
                    "mm" | "m" => d.month.into(),
                    "dd" | "d" => d.day.into(),
                    "hh" | "h" => d.hour.into(),
                    "nn" => d.minute.into(),
                    _ => d.second.into(),
                };
                let _ = write!(out, "{value:0width$}", width = part.len());
            }
        }
    }
    out
}
