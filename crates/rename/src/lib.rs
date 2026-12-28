//! New names for many files at once. This only works them out: nothing here touches a file.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A moment in local time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Date {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct File {
    pub path: PathBuf,
    pub dir: bool,
    pub size: u64,
    pub created: Date,
    pub modified: Date,
}

/// Details that take time to read from a file, so they are only asked for when a pattern uses them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Detail {
    /// When a photo was taken.
    Taken,
    Camera,
    Width,
    Height,
    Title,
    Artist,
    Album,
    Track,
    /// Length of a sound or video, "3.25" for 3 minutes 25 seconds.
    Length,
    Author,
}

impl Detail {
    /// What it is called in a sentence such as "This file has no …".
    pub fn word(self) -> &'static str {
        match self {
            Detail::Taken => "date taken",
            Detail::Camera => "camera",
            Detail::Width => "width",
            Detail::Height => "height",
            Detail::Title => "title",
            Detail::Artist => "artist",
            Detail::Album => "album",
            Detail::Track => "track number",
            Detail::Length => "playing time",
            Detail::Author => "author",
        }
    }
}

pub trait Details {
    /// `None` when this file doesn't have it.
    fn text(&self, file: usize, what: Detail) -> Option<String>;
    fn taken(&self, file: usize) -> Option<Date>;
    fn today(&self) -> Date {
        Date::default()
    }
}

/// Which part of a name "find and replace" works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    #[default]
    Name,
    Extension,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Case {
    #[default]
    Keep,
    Lower,
    Upper,
    /// Every Word Starts Large
    Title,
    /// Only the first word does
    Sentence,
}

/// How to make the new names. The steps happen in this order: pattern, find and replace, clean, case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Recipe {
    /// Such as "{taken:yyyy-mm-dd} {n}". Empty keeps the old name. The extension stays unless the
    /// pattern says {ext} itself.
    pub pattern: String,
    pub find: String,
    /// With `regex`, $1 or ${name} put in what a group found, and $$ is a dollar sign.
    pub with: String,
    pub regex: bool,
    pub match_case: bool,
    /// Only the first place found in each name.
    pub first_only: bool,
    pub part: Part,
    /// Turns underscores, "%20" and repeated spaces into single spaces and trims the ends.
    pub clean: bool,
    pub case: Case,
    pub extension_case: Case,
    pub start: i64,
    pub step: i64,
    /// At least this many digits. 0 picks as many as the highest number needs.
    pub digits: usize,
    /// Numbering starts again in every folder.
    pub per_folder: bool,
}

impl Default for Recipe {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            find: String::new(),
            with: String::new(),
            regex: false,
            match_case: false,
            first_only: false,
            part: Part::Name,
            clean: false,
            case: Case::Keep,
            extension_case: Case::Keep,
            start: 1,
            step: 1,
            digits: 0,
            per_folder: false,
        }
    }
}

/// Why a file can't get its new name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The name isn't allowed. In plain words, from `fileops::name_problem`.
    Name(String),
    /// Another file in the list gets the same name.
    Twice(usize),
    /// Something that isn't in the list already has it.
    Taken,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    pub name: String,
    pub changed: bool,
    pub problem: Option<Problem>,
    /// The recipe asks for something this file doesn't have, so it keeps its name.
    pub missing: Option<Detail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Pattern,
    Find,
    With,
}

/// Something in the recipe can't be understood.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bad {
    pub field: Field,
    /// Byte position in that field.
    pub at: usize,
    /// In plain words.
    pub why: String,
}

/// Everything a pattern can contain, with what it gives, for the list next to the pattern box.
pub const TOKENS: &[(&str, &str)] = &[
    ("{name}", "Old name without its extension"),
    ("{ext}", "Extension without the dot"),
    ("{n}", "Number in the list"),
    ("{n:3}", "Number with at least three digits"),
    ("{folder}", "Parent folder"),
    ("{date}", "Date modified"),
    ("{created}", "Date created"),
    ("{taken}", "Date taken or date modified"),
    ("{today}", "Today"),
    ("{date:yyyy-mm-dd}", "Year, month and day"),
    ("{taken:yyyy-mm-dd hh.nn.ss}", "Date and time taken"),
    ("{size}", "File size"),
    ("{camera}", "Camera model"),
    ("{width}", "Width in pixels"),
    ("{height}", "Height in pixels"),
    ("{title}", "Title"),
    ("{artist}", "Artist"),
    ("{album}", "Album"),
    ("{track}", "Track number"),
    ("{track:2}", "Two-digit track number"),
    ("{length}", "Playing time"),
    ("{author}", "Author"),
    ("{name:1-5}", "First five characters"),
    ("{name:3-}", "From the third character"),
    ("{name:-4}", "Last four characters"),
    ("{name|upper}", "Upper case"),
    ("{title|lower}", "Lower case"),
    ("{name|title}", "Title case"),
    ("{name|sentence}", "Sentence case"),
    ("{name|trim}", "Trim spaces from both ends"),
];

use regex_lite::RegexBuilder;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
mod pattern;
use pattern::{Context, Pattern};
#[cfg(test)]
mod tests;

/// Lists expensive details once each, in order of use.
pub fn needs(recipe: &Recipe) -> Vec<Detail> {
    let mut out = Vec::new();
    for (raw, field) in [
        (&recipe.pattern, Field::Pattern),
        (&recipe.with, Field::With),
    ] {
        if field == Field::With && recipe.find.is_empty() {
            continue;
        }
        if let Ok(pattern) = Pattern::parse(raw, field, recipe.regex && field == Field::With) {
            for detail in pattern.details() {
                if !out.contains(&detail) {
                    out.push(detail)
                }
            }
        }
    }
    out
}

/// Whether the new names count, so that their order and the first number matter.
pub fn counts(recipe: &Recipe) -> bool {
    let has = |s: &str, field, groups| {
        Pattern::parse(s, field, groups).is_ok_and(|p| p.uses("n"))
    };
    has(&recipe.pattern, Field::Pattern, false)
        || !recipe.find.is_empty() && has(&recipe.with, Field::With, recipe.regex)
}

fn split(name: &str, dir: bool) -> (&str, &str) {
    if !dir {
        if let Some((stem, ext)) = name
            .rsplit_once('.')
            .filter(|(s, ext)| !s.is_empty() && !ext.is_empty())
        {
            return (stem, ext);
        }
    }
    (name, "")
}
fn join(mut stem: String, ext: &str) -> String {
    if !ext.is_empty() {
        stem.push('.');
        stem.push_str(ext)
    }
    stem
}
// regex-lite folds only ASCII. Include non-ASCII variants explicitly in plain text mode.
fn literal(s: &str, match_case: bool) -> String {
    if s.is_ascii() || match_case {
        return regex_lite::escape(s);
    }
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii() {
            out.push_str(&regex_lite::escape(&c.to_string()))
        } else {
            out.push_str("(?:");
            out.push(c);
            out.push('|');
            out.extend(c.to_uppercase());
            out.push('|');
            out.extend(c.to_lowercase());
            out.push(')');
        }
    }
    out
}
fn clean(s: &str) -> String {
    s.replace('_', " ")
        .replace("%20", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn casing(s: &str, case: Case) -> String {
    match case {
        Case::Keep => return s.into(),
        Case::Upper => return s.to_uppercase(),
        Case::Lower => return s.to_lowercase(),
        _ => (),
    }
    let mut out = String::with_capacity(s.len());
    let mut first = true;
    let mut tail = s;
    while !tail.is_empty() {
        let start = tail.find(char::is_alphanumeric).unwrap_or(tail.len());
        out.push_str(&tail[..start]);
        tail = &tail[start..];
        let end = tail
            .find(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’')
            .unwrap_or(tail.len());
        let word = &tail[..end];
        tail = &tail[end..];
        let Some(c) = word.chars().next() else { break };
        if case == Case::Title
            && word.chars().filter(|c| c.is_uppercase()).count() > 1
            && !word.chars().any(char::is_lowercase)
        {
            out.push_str(word)
        } else {
            let lower = word.to_lowercase();
            let minor = matches!(
                lower.as_str(),
                "a" | "an"
                    | "and"
                    | "as"
                    | "at"
                    | "but"
                    | "by"
                    | "for"
                    | "from"
                    | "in"
                    | "of"
                    | "on"
                    | "or"
                    | "the"
                    | "to"
                    | "with"
            );
            if first || (case == Case::Title && (!minor || !tail.contains(char::is_alphanumeric))) {
                out.extend(c.to_uppercase());
                out.push_str(&word[c.len_utf8()..].to_lowercase())
            } else {
                out.push_str(&lower)
            }
        }
        first = false;
    }
    out
}
fn key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_uppercase()
}
fn numbering(files: &[File], r: &Recipe) -> (Vec<i128>, usize) {
    let mut counters = HashMap::new();
    let mut values = Vec::with_capacity(files.len());
    let mut width = 1;
    for (i, f) in files.iter().enumerate() {
        let k = if r.per_folder {
            let count = counters
                .entry(key(f.path.parent().unwrap_or(Path::new(""))))
                .or_insert(0usize);
            *count += 1;
            *count - 1
        } else {
            i
        };
        let n = r.start as i128 + k as i128 * r.step as i128;
        width = width.max(n.unsigned_abs().checked_ilog10().unwrap_or(0) as usize + 1);
        values.push(n);
    }
    (
        values,
        if r.digits == 0 {
            width
        } else {
            r.digits.min(256)
        },
    )
}

/// Preview a batch in list order. Existing selected names are free unless another result keeps them.
pub fn plan(
    files: &[File],
    recipe: &Recipe,
    details: &dyn Details,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<Vec<Renamed>, Bad> {
    let pattern = Pattern::parse(&recipe.pattern, Field::Pattern, false)?;
    let find = if recipe.find.is_empty() {
        None
    } else {
        let expr = if recipe.regex {
            recipe.find.clone()
        } else {
            literal(&recipe.find, recipe.match_case)
        };
        let regex = RegexBuilder::new(&expr)
            .case_insensitive(!recipe.match_case)
            .build()
            .map_err(|e| Bad {
                field: Field::Find,
                at: 0,
                why: format!("Check the search expression ({e})."),
            })?;
        Some((
            regex,
            Pattern::parse(&recipe.with, Field::With, recipe.regex)?,
        ))
    };
    let (nums, width) = numbering(files, recipe);
    let selected: HashSet<_> = files.iter().map(|f| key(&f.path)).collect();
    let mut used = HashMap::with_capacity(files.len());
    let mut rows: Vec<Renamed> = Vec::with_capacity(files.len());
    for (i, file) in files.iter().enumerate() {
        let old = file.path.file_name().unwrap_or_default().to_string_lossy();
        let (stem, ext) = split(&old, file.dir);
        let ctx = Context {
            file,
            details,
            index: i,
            stem,
            ext,
            number: nums[i],
            width,
            missing: Cell::new(None),
        };
        let name = if recipe.pattern.is_empty() {
            old.to_string()
        } else {
            let value = pattern.render(&ctx, None);
            if pattern.extension {
                value
            } else {
                join(value, ext)
            }
        };
        let (base, suffix) = split(&name, file.dir);
        let (mut base, mut suffix) = if let Some((regex, replacement)) = &find {
            let input = match recipe.part {
                Part::Name => base,
                Part::Extension => suffix,
                Part::Both => &name,
            };
            let mut dst = String::new();
            let mut end = 0;
            for cap in regex.captures_iter(input) {
                let Some(m) = cap.get(0) else { continue };
                dst.push_str(&input[end..m.start()]);
                dst.push_str(&replacement.render(&ctx, Some(&cap)));
                end = m.end();
                if recipe.first_only || dst.len() > 65536 {
                    break;
                }
            }
            dst.push_str(&input[end..]);
            match recipe.part {
                Part::Name => (dst, suffix.to_string()),
                Part::Extension if !file.dir => (base.to_string(), dst),
                Part::Extension => (base.to_string(), String::new()),
                Part::Both => {
                    let (s, e) = split(&dst, file.dir);
                    (s.to_string(), e.to_string())
                }
            }
        } else {
            (base.to_string(), suffix.to_string())
        };
        if recipe.clean {
            base = clean(&base);
            suffix = clean(&suffix)
        }
        let mut name = join(
            casing(&base, recipe.case),
            &casing(&suffix, recipe.extension_case),
        );
        let missing = ctx.missing.get();
        if missing.is_some() {
            name = old.to_string();
        }
        let changed = name != old;
        let mut problem = fileops::name_problem(&name).map(|reason| Problem::Name(reason.into()));
        if problem.is_none() {
            let path = file.path.with_file_name(&name);
            let k = key(&path);
            if let Some(&other) = used.get(&k) {
                problem = Some(Problem::Twice(other));
                rows[other].problem = Some(Problem::Twice(i));
            } else {
                if !selected.contains(&k) && exists(&path) {
                    problem = Some(Problem::Taken)
                }
                used.insert(k, i);
            }
        }
        rows.push(Renamed {
            name,
            changed,
            problem,
            missing,
        })
    }
    Ok(rows)
}
