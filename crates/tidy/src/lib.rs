//! Rules that sort a folder: which file goes where. Only plans, nothing here touches a file.

use regex_lite::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Files as the app lists them.
#[derive(Clone, Debug)]
pub struct File {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// Local time in seconds since 1970.
    pub modified: i64,
    /// Local time in seconds since 1970.
    pub added: i64,
    /// One of [`KINDS`], or an empty string when unknown.
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub name: String,
    pub on: bool, // default true
    /// An empty list never matches.
    pub when: Vec<Test>,
    pub any: bool,
    pub to: String,
    /// Only the stem changes. An empty pattern keeps the original name.
    pub rename: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Test {
    Kind(Vec<String>), // file.kind is one of these (ignoring case)
    Ext(Vec<String>),  // extension is one of these, given with or without dot, any case; "tar.gz" also works
    NameHas(String), // name contains this (ignoring case, Unicode); "*" and "?" act as wildcards for the whole name when present
    Matches(String), // regular expression on the name, ignoring case; a broken one never matches and is reported by check()
    LargerThan(u64),
    SmallerThan(u64), // bytes
    OlderThan(u32),
    NewerThan(u32), // days since `added`
    Folder(bool),   // folders are left alone unless a rule has Folder(true)
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            name: String::new(),
            on: true,
            when: vec![],
            any: false,
            to: String::new(),
            rename: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub file: usize,
    pub rule: usize,
    /// Includes the final name. Relative paths start at the folder being sorted.
    pub to: PathBuf,
}

pub const TOKENS: &[(&str, &str)] = &[
    ("{kind}", "Images, Documents, Music and other kinds"),
    ("{ext}", "Lower-case extension, or none"),
    ("{EXT}", "Upper-case extension, or NONE"),
    ("{year}", "Year modified"),
    ("{month}", "Month from 01 to 12"),
    ("{day}", "Day from 01 to 31"),
    ("{month-name}", "January, February and so on"),
    ("{first}", "First letter or #"),
    ("{name}", "Name without the extension"),
    ("{size}", "Small, Medium or Large"),
];
pub const MONTHS: [&str; 12] = [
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
fn date(seconds: i64) -> (i64, usize, i64) {
    // Start the year in March, so the leap day comes last in each four-year cycle.
    let days = seconds.div_euclid(86400) + 719468;
    let era = days.div_euclid(146097);
    let d = days.rem_euclid(146097);
    let y = (d - d / 1460 + d / 36524 - d / 146096) / 365;
    let day = d - (365 * y + y / 4 - y / 100);
    let m = (5 * day + 2) / 153;
    let month = if m < 10 { m + 3 } else { m - 9 };
    (400 * era + y + i64::from(month <= 2), month as usize, day - (153 * m + 2) / 5 + 1)
}
/// What a file can be, and the folder that `{kind}` puts it in.
pub const KINDS: &[(&str, &str)] = &[
    ("image", "Images"),
    ("document", "Documents"),
    ("audio", "Music"),
    ("video", "Videos"),
    ("archive", "Archives"),
    ("program", "Programs"),
    ("code", "Code"),
    ("web", "Web pages"),
    ("book", "Books"),
    ("mail", "Mail"),
    ("font", "Fonts"),
    ("model", "3D models"),
    ("disk", "Disk images"),
    ("data", "Data"),
    ("shortcut", "Shortcuts"),
];
fn kind(s: &str) -> &'static str {
    KINDS.iter().find(|k| k.0 == s).map_or("Other", |k| k.1)
}
fn split(f: &File) -> (&str, &str) {
    if !f.dir {
        if let Some((a, b)) = f.name.rsplit_once('.').filter(|(a, b)| !a.is_empty() && !b.is_empty()) {
            return (a, b);
        }
    }
    (&f.name, "")
}
fn token(word: &str, file: &File) -> String {
    let (name, ext) = split(file);
    let ext = if ext.is_empty() { "none" } else { ext };
    match word {
        "{kind}" => kind(&file.kind.to_lowercase()).into(),
        "{name}" => name.into(),
        "{first}" => file
            .name
            .chars()
            .next()
            .filter(|c| c.is_alphabetic())
            .map_or_else(|| "#".into(), |c| c.to_uppercase().collect()),
        "{ext}" => ext.to_lowercase(),
        "{EXT}" => ext.to_uppercase(),
        "{size}" => match file.size {
            0..1_000_000 => "Small",
            1_000_000..100_000_000 => "Medium",
            _ => "Large",
        }
        .into(),
        _ => {
            let (y, m, d) = date(file.modified);
            match word {
                "{year}" => format!("{y:04}"),
                "{month}" => format!("{m:02}"),
                "{day}" => format!("{d:02}"),
                _ => MONTHS[m - 1].into(),
            }
        }
    }
}
fn invalid(c: char) -> bool {
    c.is_control() || r#"\/<>:"|?*"#.contains(c)
}
fn reserved(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$" | "CLOCK$")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
}
fn valid(s: &str) -> bool {
    !s.is_empty()
        && !s.ends_with(['.', ' '])
        && !s.contains(invalid)
        && !reserved(s)
        && s.encode_utf16().count() <= 255
}
fn clean(s: &str) -> String {
    let mut s = s.trim_end_matches(['.', ' ']).replace(invalid, "_");
    if s.is_empty() || reserved(&s) {
        s.insert(0, '_')
    }
    s
}
struct Pattern<'a> {
    parts: Vec<(&'a str, bool)>,
}
impl<'a> Pattern<'a> {
    fn parse(mut s: &'a str) -> Result<Self, String> {
        let mut parts = Vec::new();
        let mut sample = String::new();
        while !s.is_empty() {
            let (piece, n, token) = if s.starts_with("{{") || s.starts_with("}}") {
                (&s[..1], 2, false)
            } else if s.starts_with('{') {
                let end = s.find('}').ok_or("Close the token with }.")? + 1;
                let word = &s[..end];
                if !TOKENS.iter().any(|t| t.0 == word) {
                    return Err(format!("Unknown token {word}."));
                }
                (word, end, true)
            } else {
                let n = s.find(['{', '}']).unwrap_or(s.len());
                if n == 0 {
                    return Err("Missing opening brace.".into());
                }
                (&s[..n], n, false)
            };
            sample.push_str(if token { "_" } else { piece });
            parts.push((piece, token));
            s = &s[n..];
        }
        if !valid(&sample) {
            return Err("Use a valid Windows name for each part of the destination.".into());
        }
        Ok(Self { parts })
    }
    fn render(&self, file: &File) -> String {
        let mut name = String::new();
        for &(piece, is_token) in &self.parts {
            if is_token {
                name.push_str(&clean(&token(piece, file)))
            } else {
                name.push_str(piece)
            }
        }
        clean(&name)
    }
}
struct Target<'a> {
    root: PathBuf,
    dirs: Vec<Pattern<'a>>,
    rename: Option<Pattern<'a>>,
}
impl<'a> Target<'a> {
    fn new(r: &'a Rule) -> Result<Self, String> {
        let rename = if r.rename.is_empty() { None } else { Some(Pattern::parse(&r.rename)?) };
        let mut s = r.to.as_str();
        let mut root = PathBuf::new();
        if s.is_empty() && rename.is_none() {
            return Err("Choose a folder or a new name.".into());
        }
        if matches!(s.as_bytes(),[letter,b':',b'/'|b'\\',..] if letter.is_ascii_alphabetic()) {
            root.push(&s[..3]);
            s = &s[3..];
        } else if s.starts_with(r"\\") || s.starts_with("//") {
            let mut names = s[2..].splitn(3, ['/', '\\']);
            let server = names.next().unwrap_or_default();
            let share = names.next().unwrap_or_default();
            if !valid(server) || !valid(share) || server.contains(['{', '}']) || share.contains(['{', '}']) {
                return Err("Give a server and share name.".into());
            }
            root.push(format!(r"\\{server}\{share}"));
            s = match names.next() {
                Some("") => return Err("Remove the last separator.".into()),
                Some(v) => v,
                None => "",
            };
        }
        let dirs = if s.is_empty() {
            vec![]
        } else {
            s.split(['/', '\\']).map(Pattern::parse).collect::<Result<_, _>>()?
        };
        Ok(Self { root, dirs, rename })
    }
    fn path(&self, f: &File) -> Option<PathBuf> {
        let mut path = self.root.clone();
        for dir in &self.dirs {
            let part = dir.render(f);
            if !valid(&part) {
                return None;
            }
            path.push(part)
        }
        let name = if let Some(pattern) = &self.rename {
            let mut s = pattern.render(f);
            let ext = split(f).1;
            if !ext.is_empty() {
                s.push('.');
                s.push_str(ext)
            }
            s
        } else {
            f.name.clone()
        };
        if !valid(&name) {
            return None;
        }
        let same = |v: &std::ffi::OsStr| v.to_string_lossy().to_lowercase() == f.name.to_lowercase();
        // A folder cannot be moved into one of its own children.
        if !path.is_absolute() && f.dir && path.iter().next().is_some_and(same) {
            return None;
        }
        path.push(name);
        (!same(path.as_os_str())).then_some(path)
    }
}

enum Prepared {
    Kind(Vec<String>),
    Ext(Vec<String>),
    Contains(String),
    Glob(Regex),
    Match(Regex),
    Number(Test),
}
fn expression(s: &str) -> Result<Regex, String> {
    RegexBuilder::new(s)
        .case_insensitive(true)
        .build()
        .map_err(|e| format!("Check the regular expression ({e})."))
}
impl Prepared {
    fn new(test: &Test) -> Result<Self, String> {
        Ok(match test {
            Test::Kind(k) => Self::Kind(k.iter().map(|v| v.to_lowercase()).collect()),
            Test::Ext(ext) => Self::Ext(
                ext.iter().map(|v| format!(".{}", v.trim_start_matches('.').to_lowercase())).collect(),
            ),
            Test::Matches(s) => Self::Match(expression(s)?),
            Test::NameHas(s) if s.contains(['*', '?']) => {
                let mut regex = String::from("(?s)^");
                for c in s.to_lowercase().chars() {
                    match c {
                        '*' => regex.push_str(".*"),
                        '?' => regex.push('.'),
                        _ => regex.push_str(&regex_lite::escape(&c.to_string())),
                    }
                }
                regex.push('$');
                Self::Glob(expression(&regex)?)
            }
            Test::NameHas(s) => Self::Contains(s.to_lowercase()),
            other => Self::Number(other.clone()),
        })
    }
    fn passes(&self, f: &File, name: &str, kind: &str, age: i64) -> bool {
        match self {
            Self::Kind(options) => options.iter().any(|k| k == kind),
            Self::Ext(ext) => !f.dir && ext.iter().any(|e| name.len() > e.len() && name.ends_with(e)),
            Self::Contains(s) => name.contains(s),
            Self::Glob(regex) => regex.is_match(name),
            Self::Match(regex) => regex.is_match(&f.name),
            Self::Number(Test::LargerThan(size)) => f.size > *size,
            Self::Number(Test::SmallerThan(size)) => f.size < *size,
            Self::Number(Test::OlderThan(days)) => age > i64::from(*days) * 86400,
            Self::Number(Test::NewerThan(days)) => age < i64::from(*days) * 86400,
            Self::Number(Test::Folder(dir)) => f.dir == *dir,
            _ => false,
        }
    }
}
/// What is wrong with a condition, such as an expression that isn't complete yet.
pub fn problem(test: &Test) -> Option<String> {
    Prepared::new(test).err()
}
/// Report invalid rules before applying them to a listing.
pub fn check(r: &Rule) -> Vec<String> {
    let mut errors = Vec::new();
    if r.when.is_empty() {
        errors.push("Choose at least one condition.".into())
    }
    for test in &r.when {
        if let Err(e) = Prepared::new(test) {
            errors.push(e)
        }
    }
    if let Err(e) = Target::new(r) {
        errors.push(e)
    }
    errors
}

/// The first matching rule owns the decision, including a decision to stay put.
pub fn plan(files: &[File], rules: &[Rule], now: i64) -> Vec<Step> {
    let prepared: Vec<_> = rules
        .iter()
        .enumerate()
        .filter(|(_, r)| r.on && !r.when.is_empty())
        .filter_map(|(index, r)| {
            let target = Target::new(r).ok()?;
            let tests = r.when.iter().map(|t| Prepared::new(t).ok()).collect::<Vec<_>>();
            Some((index, target, tests, r.any, r.when.contains(&Test::Folder(true))))
        })
        .collect();
    let mut steps = Vec::new();
    for (file, f) in files.iter().enumerate() {
        let name = f.name.to_lowercase();
        let kind = f.kind.to_lowercase();
        let age = now.saturating_sub(f.added);
        for (rule, target, tests, any, folders) in &prepared {
            if f.dir && !folders {
                continue;
            }
            let passes =
                |t: &Option<Prepared>| t.as_ref().is_some_and(|test| test.passes(f, &name, &kind, age));
            if if *any { tests.iter().any(passes) } else { tests.iter().all(passes) } {
                if let Some(to) = target.path(f) {
                    steps.push(Step { file, rule: *rule, to })
                }
                break;
            }
        }
    }
    steps
}

/// The special ones come before the general ones, so that they get their files.
pub fn examples() -> Vec<Rule> {
    let example = |name: &str, to: &str, when: Vec<Test>| Rule {
        name: name.into(),
        to: to.into(),
        on: false,
        when,
        ..Rule::default()
    };
    let named = |name: &str, to: &str, words: &[&str]| Rule {
        any: true,
        ..example(name, to, words.iter().map(|w| Test::NameHas((*w).into())).collect())
    };
    let of = |k: &str| Test::Kind(vec![k.into()]);
    let mut rules = vec![
        named("Screenshots", "Screenshots", &["screenshot*", "screen shot*", "bildschirmfoto*"]),
        named(
            "Invoices and receipts",
            r"Invoices\{year}",
            &["invoice", "receipt", "rechnung", "quittung", "facture"],
        ),
        example("Old installers", "Old installers", vec![of("program"), Test::OlderThan(30)]),
        example("Large files", "Large files", vec![Test::LargerThan(500 << 20)]),
    ];
    rules.extend(KINDS[..6].iter().map(|k| example(k.1, k.1, vec![of(k.0)])));
    rules.push(example("Old files", r"Older\{year}", vec![Test::OlderThan(90)]));
    rules
}

#[cfg(test)]
mod tests {
    use super::*;
    fn file(name: &str) -> File {
        File {
            name: name.into(),
            dir: false,
            size: 1_000_000,
            modified: 951782400,
            added: 0,
            kind: "Image".into(),
        }
    }
    fn rule(to: &str) -> Rule {
        Rule { when: vec![Test::LargerThan(0)], to: to.into(), ..Default::default() }
    }
    fn run(f: File, r: Rule) -> Vec<Step> {
        plan(&[f], &[r], 86401)
    }
    #[test]
    fn conditions() {
        let mut r = rule("a");
        r.when = vec![
            Test::NameHas("été".into()),
            Test::NameHas("?té*.gz".into()),
            Test::Kind(vec!["IMAGE".into()]),
            Test::Ext(vec![".tar.gz".into()]),
            Test::Matches("TAR".into()),
            Test::LargerThan(1),
            Test::SmallerThan(2_000_000),
            Test::OlderThan(1),
            Test::NewerThan(2),
            Test::Folder(false),
        ];
        let f = file("ÉTÉ0.Tar.GZ");
        assert_eq!(run(f.clone(), r.clone()).len(), 1);
        r.when.push(Test::NameHas("TAR*".into()));
        assert!(run(f.clone(), r.clone()).is_empty());
        r.any = true;
        assert_eq!(run(f.clone(), r.clone()).len(), 1);
        r.when = vec![Test::Matches("[".into())];
        assert!(!check(&r).is_empty());
        assert!(problem(&r.when[0]).is_some() && problem(&Test::LargerThan(1)).is_none());
        assert!(run(f.clone(), r.clone()).is_empty());
        r.when.clear();
        r.any = false;
        assert!(run(f, r).is_empty());
    }
    #[test]
    fn priority() {
        let mut r = rule("new");
        r.rename = "same".into();
        let mut off = r.clone();
        off.on = false;
        let files = [file("a.JPG"), file("b.JPG")];
        let steps = plan(&files, &[off, r, rule("ignored")], 0);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].to, steps[1].to);
        assert_eq!(steps[0].rule, 1);
        let mut unchanged = rule("");
        unchanged.rename = "{name}".into();
        assert!(plan(&files, &[unchanged, rule("other")], 0).is_empty());
        let mut dir = file("a.b");
        dir.dir = true;
        let mut r = rule("a.b/sub");
        assert!(run(dir.clone(), r.clone()).is_empty());
        r.when.push(Test::Folder(true));
        assert!(run(dir.clone(), r.clone()).is_empty());
        r.to = "other".into();
        assert_eq!(run(dir, r)[0].to, PathBuf::from("other/a.b"));
    }
    #[test]
    fn tokens() {
        let mut r = rule(r"D:\Sorted/{kind}/{year}-{month}-{day}/{month-name}/{size}/{first}/{EXT}/{ext}");
        r.rename = "{{{name}}}".into();
        let rows = run(file("étoile.PnG"), r);
        assert_eq!(
            rows[0].to,
            PathBuf::from("D:/Sorted/Images/2000-02-29/February/Medium/É/PNG/png/{étoile}.PnG")
        );
        let p = run(file("🎵"), rule(r"\\server\share\{first}/{ext}"));
        assert_eq!(p[0].to, PathBuf::from(r"\\server\share\#\none\🎵"));
        for (n, label) in [(999999, "Small"), (99999999, "Medium"), (100000000, "Large")] {
            let mut f = file("a");
            f.size = n;
            assert_eq!(token("{size}", &f), label)
        }
        assert_eq!(kind("audio"), "Music");
        assert_eq!(kind("program"), "Programs");
        assert_eq!(kind(""), "Other");
        assert_eq!(date(-1), (1969, 12, 31));
        assert_eq!(date(0), (1970, 1, 1));
        assert_eq!(date(951782399), (2000, 2, 28));
        assert_eq!(date(951868800), (2000, 3, 1));
        assert_eq!(date(-2203891200), (1900, 3, 1));
        let _ = date(i64::MIN);
        let _ = date(i64::MAX);
    }
    #[test]
    fn paths() {
        for s in [
            "",
            "..",
            "a/./r",
            "a//b",
            "a/D:/x",
            "a\\",
            "/x",
            "C:relative",
            "CON.txt",
            "Lpt1",
            "nul",
            "aux.",
            "a ",
            "a:b",
            "a?",
            "a*",
            "a<",
            "a>",
            "a|",
            "a\"",
            "a\n",
            "{unknown}",
            r"\\?\D:\x",
        ] {
            let r = rule(s);
            assert!(!check(&r).is_empty(), "{s}");
            assert!(run(file("a"), r).is_empty())
        }
        for s in ["..", "CON.txt", "a:b", "ends.", "a/b", "a\\..\\b", "a*", "LPT1", "NUL.txt"] {
            assert!(run(file(s), rule("Other")).is_empty());
            let mut r = rule("{name}");
            r.rename = "safe".into();
            let steps = run(file(s), r);
            for step in steps {
                assert!(!step.to.is_absolute());
                assert!(step.to.iter().all(|p| valid(&p.to_string_lossy())))
            }
        }
        assert_eq!(run(file(&"x".repeat(255)), rule("a")).len(), 1);
        let rules = examples();
        assert_eq!(rules.len(), 11);
        assert!(rules.iter().all(|r| !r.on && check(r).is_empty()))
    }
    #[test]
    fn missing_and_unknown() {
        use serde::de::value::{Error, MapDeserializer};
        for fields in [vec![("to", "Images")], vec![("to", "Images"), ("extra", "new")]] {
            let got = Rule::deserialize(MapDeserializer::<_, Error>::new(fields.into_iter())).unwrap();
            assert!(got.on);
            assert_eq!(got.to, "Images");
        }
    }
    #[test]
    fn settings_round_trip() {
        let rules = examples();
        let saved = serde_json::to_vec(&rules).unwrap();
        assert_eq!(serde_json::from_slice::<Vec<Rule>>(&saved).unwrap(), rules);
    }
    #[test]
    fn speed() {
        let mut rules: Vec<_> = (0..19)
            .map(|i| Rule { when: vec![Test::Matches(format!("^unmatched{i}"))], ..rule("Other") })
            .collect();
        rules.push(rule("{year}/{kind}"));
        for n in [5000, 50000] {
            let files = vec![file("photo.JPG"); n];
            let start = std::time::Instant::now();
            assert_eq!(plan(&files, &rules, 0).len(), n);
            eprintln!("{n} files with 20 rules {:?}", start.elapsed());
        }
    }
}
