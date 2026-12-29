//! Colours for source code in previews, and a reader for Markdown.
//!
//! One small scanner reads every language, steered by a table that says what comments, strings
//! and keywords look like there. It is meant for looking at files, not for compiling them: being
//! right about nearly everything in no time beats being right about everything slowly.

pub mod markdown;
mod table;

/// What a stretch of text is. The app decides on the colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub enum Token {
    #[default]
    Plain,
    Keyword,
    /// Types and other names that usually start with a capital letter, and built-in types.
    Type,
    /// A name followed by an opening bracket.
    Function,
    String,
    Number,
    Comment,
    /// Attributes, decorators, preprocessor lines.
    Meta,
    /// A tag in HTML or XML, or a key in JSON, YAML and TOML.
    Name,
    Operator,
    Heading,
    Strong,
    Link,
    /// Lines in a diff.
    Added,
    Removed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Code,
    Css,
    Markup,
    Yaml,
    Ini,
    Markdown,
    Diff,
    Log,
}

/// How to read one language.
pub struct Lang {
    pub name: &'static str,
    /// File extensions and whole file names, separated by spaces.
    files: &'static str,
    kind: Kind,
    /// What starts a comment that runs to the end of the line.
    line: &'static [&'static str],
    block: &'static [(&'static str, &'static str)],
    /// Strings that can span lines.
    long: &'static [(&'static str, &'static str)],
    quotes: &'static str,
    /// What starts a line of its own kind, such as `#` in C or `@` in Java.
    meta: &'static str,
    /// What starts a variable, such as `$` in shell scripts.
    sigil: &'static str,
    keywords: &'static str,
    types: &'static str,
    /// Upper and lower case mean the same.
    any_case: bool,
}

/// What a line leaves open for the next one, such as a block comment. Cheap to copy, so the app
/// can keep one per line and start anywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct State(pub u32);

// The low byte of a state says what is open and the rest how deep, or which of several.
const COMMENT: u32 = 1;
const LONG: u32 = 2;
const TAG: u32 = 3;
const SCRIPT: u32 = 4;
const STYLE: u32 = 5;
const FENCE: u32 = 6;

/// Finds the language of a file from its extension (lower case, no dot), its name (for files such
/// as `Makefile`) and its first line (for `#!/usr/bin/env python`). `None` means plain text.
pub fn lang(ext: &str, name: &str, first_line: &str) -> Option<&'static Lang> {
    let by = |w: &str| table::ALL.iter().find(|l| l.files.split(' ').any(|f| f == w));
    let name = name.to_lowercase();
    if !name.is_empty() {
        // Files such as "Dockerfile.dev" and ".env.local".
        let start = name.trim_start_matches('.').split('.').next().unwrap_or("");
        if let Some(l) = by(&format!("={name}")).or_else(|| by(&format!("={start}"))) {
            return Some(l);
        }
    }
    if !ext.is_empty() {
        if let Some(l) = by(ext) {
            return Some(l);
        }
    }
    let program = first_line.strip_prefix("#!")?.rsplit(['/', ' ']).next()?;
    let program = program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    by(match program {
        "python" => "py",
        "node" | "deno" | "bun" => "js",
        "ruby" => "rb",
        "perl" => "pl",
        "pwsh" => "ps1",
        "lua" => "lua",
        "php" => "php",
        _ => "sh",
    })
}

struct Scan<'a> {
    s: &'a str,
    b: &'a [u8],
    at: usize,
    out: &'a mut Vec<(u32, Token)>,
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}
fn has(words: &str, w: &str) -> bool {
    !w.is_empty() && words.split(' ').any(|k| k == w)
}

/// Whether what comes next is the name of a function being defined.
fn declares(before: &str) -> bool {
    let t = before.trim_end();
    t.len() < before.len() && ["fn", "def", "func", "fun", "function"].iter().any(|w| t.strip_suffix(w).is_some_and(|r| !r.ends_with(|c: char| c.is_alphanumeric() || c == '_')))
}

impl Scan<'_> {
    /// Everything up to `end` is this.
    fn put(&mut self, end: usize, t: Token) {
        if end <= self.at {
            return;
        }
        self.at = end;
        match self.out.last_mut() {
            Some(l) if l.1 == t => l.0 = end as u32,
            _ => self.out.push((end as u32, t)),
        }
    }
    fn starts(&self, w: &str) -> bool {
        self.b[self.at..].starts_with(w.as_bytes())
    }
    fn find(&self, from: usize, w: &str) -> Option<usize> {
        self.s.get(from..)?.find(w).map(|i| from + i)
    }
    fn word_end(&self, from: usize) -> usize {
        self.b[from..].iter().position(|c| !is_word(*c)).map_or(self.b.len(), |i| from + i)
    }
    fn next_solid(&self, from: usize) -> Option<u8> {
        self.b[from.min(self.b.len())..].iter().copied().find(|c| !matches!(c, b' ' | b'\t'))
    }
    /// The end of a string that starts at `from` with this quote.
    fn string_end(&self, from: usize, q: u8) -> usize {
        let mut i = from + 1;
        while i < self.b.len() {
            match self.b[i] {
                b'\\' => i += 1,
                c if c == q => return i + 1,
                _ => {}
            }
            i += 1;
        }
        // An escape at the very end could otherwise step past it or into a character.
        self.b.len()
    }
    fn number_end(&self, from: usize) -> usize {
        let mut i = from;
        while let Some(&c) = self.b.get(i) {
            let exponent = matches!(c, b'+' | b'-') && matches!(self.b[i - 1], b'e' | b'E') && !self.b[from..].starts_with(b"0x");
            let dot = c == b'.' && self.b.get(i + 1).is_some_and(u8::is_ascii_digit);
            if !(c.is_ascii_alphanumeric() || c == b'_' || c == b'%' || dot || i > from && exponent) {
                break;
            }
            i += 1;
        }
        i.max(from + 1)
    }
}

/// Reads one line (without its line break) and adds its parts to `out`, as (where the part ends,
/// what it is). The parts follow each other without gaps and the last one ends at `text.len()`.
/// Offsets are bytes and always on character boundaries.
pub fn line(lang: &Lang, state: &mut State, text: &str, out: &mut Vec<(u32, Token)>) {
    let from = out.len();
    let mut s = Scan { s: text, b: text.as_bytes(), at: 0, out };
    match lang.kind {
        Kind::Code | Kind::Css => code(lang, state, &mut s, text.len()),
        Kind::Markup => markup(state, &mut s),
        Kind::Yaml | Kind::Ini => keyed(lang, state, &mut s),
        Kind::Markdown => prose(state, &mut s),
        Kind::Diff => {
            let t = match text.as_bytes() {
                [b'+', b'+', b'+', ..] | [b'-', b'-', b'-', ..] => Token::Strong,
                [b'+', ..] | [b'>', ..] => Token::Added,
                [b'-', ..] | [b'<', ..] => Token::Removed,
                [b'@', ..] => Token::Meta,
                [b'd', b'i', b'f', b'f', ..] | [b'i', b'n', b'd', b'e', b'x', ..] => Token::Comment,
                _ => Token::Plain,
            };
            s.put(text.len(), t);
        }
        Kind::Log => log(&mut s),
    }
    let len = text.len();
    s.put(len, Token::Plain);
    // Bytes were stepped over one at a time in places, so make sure no part splits a character.
    for p in &mut out[from..] {
        while !text.is_char_boundary(p.0 as usize) {
            p.0 += 1;
        }
    }
}

fn code(l: &Lang, state: &mut State, s: &mut Scan, end: usize) {
    'again: while s.at < end {
        match state.0 & 0xff {
            COMMENT => {
                let (which, mut depth) = ((state.0 >> 8) & 0xff, state.0 >> 16);
                let (open, close) = l.block[(which as usize).min(l.block.len() - 1)];
                let mut i = s.at;
                loop {
                    // Rust and Swift allow comments inside comments.
                    let e = if matches!(l.name, "Rust" | "Swift") {
                        let Some(at) = s.b[i..end].windows(2).position(|w| w == b"/*" || w == b"*/") else { return s.put(end, Token::Comment) };
                        if s.b[i + at] == b'/' {
                            depth += 1;
                            state.0 = COMMENT | which << 8 | depth << 16;
                            i += at + open.len();
                            continue;
                        }
                        i + at
                    } else {
                        let Some(e) = s.find(i, close).filter(|e| e + close.len() <= end) else { return s.put(end, Token::Comment) };
                        e
                    };
                    i = e + close.len();
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                    state.0 = COMMENT | which << 8 | depth << 16;
                }
                s.put(i, Token::Comment);
                state.0 = 0;
                continue;
            }
            LONG => {
                let close = l.long[((state.0 >> 8) as usize).min(l.long.len() - 1)].1;
                let mut i = s.at;
                loop {
                    let Some(e) = s.find(i, close).filter(|e| e + close.len() <= end) else { return s.put(end, Token::String) };
                    i = e + close.len();
                    let slashes = s.b[..e].iter().rev().take_while(|c| **c == b'\\').count();
                    if slashes % 2 == 0 || close.len() > 1 {
                        break;
                    }
                }
                s.put(i, Token::String);
                state.0 = 0;
                continue;
            }
            _ => {}
        }
        let c = s.b[s.at];
        if c.is_ascii_whitespace() {
            s.put(s.at + 1, Token::Plain);
            continue;
        }
        let first = s.b[..s.at].iter().all(u8::is_ascii_whitespace);
        for w in l.line {
            // In a shell, `#` only counts at the start of a word, and "REM" has to be a word.
            let alone = w.len() > 1 && !w.as_bytes()[0].is_ascii_alphabetic() || s.at == 0 || s.b[s.at - 1].is_ascii_whitespace() || *w == ";";
            let whole = !w.as_bytes()[0].is_ascii_alphabetic() || !s.b.get(s.at + w.len()).is_some_and(|c| is_word(*c));
            let same = s.b.get(s.at..s.at + w.len()).is_some_and(|b| if l.any_case { b.eq_ignore_ascii_case(w.as_bytes()) } else { b == w.as_bytes() });
            if same && alone && whole {
                return s.put(end, Token::Comment);
            }
        }
        for (i, (open, _)) in l.block.iter().enumerate() {
            if s.starts(open) {
                s.put(s.at + open.len(), Token::Comment);
                state.0 = COMMENT | (i as u32) << 8;
                continue 'again;
            }
        }
        for (i, (open, _)) in l.long.iter().enumerate() {
            if s.starts(open) {
                s.put(s.at + open.len(), Token::String);
                state.0 = LONG | (i as u32) << 8;
                continue 'again;
            }
        }
        let next = s.b.get(s.at + 1).copied().unwrap_or(0);
        if l.meta.as_bytes().contains(&c) {
            if c == b'#' && l.name == "Rust" {
                if matches!(next, b'[' | b'!') {
                    let e = s.find(s.at, "]").map_or(end, |e| e + 1);
                    s.put(e.min(end), Token::Meta);
                    continue;
                }
            } else if c == b'#' && first {
                // `#include <x>`: the word, and then the rest as usual.
                let w = s.b[s.at + 1..end].iter().position(|c| !matches!(c, b' ' | b'\t')).map_or(end, |i| s.at + 1 + i);
                s.put(s.word_end(w).min(end), Token::Meta);
                continue;
            } else if c == b'@' && is_word(next) {
                s.put(s.word_end(s.at + 1), Token::Meta);
                continue;
            }
        }
        if l.sigil.as_bytes().contains(&c) && (is_word(next) || next == b'{') {
            let e = if next == b'{' { s.find(s.at, "}").map_or(end, |e| e + 1) } else { s.word_end(s.at + 1) };
            s.put(e.min(end), Token::Name);
            continue;
        }
        if l.quotes.as_bytes().contains(&c) {
            if c == b'\'' && l.name == "Rust" {
                // A lifetime looks like a string that never ends.
                let closes = next == b'\\' || s.s[s.at + 1..].char_indices().nth(1).is_some_and(|(_, c)| c == '\'');
                if !closes {
                    s.put(s.word_end(s.at + 1).max(s.at + 1), Token::Type);
                    continue;
                }
            }
            let e = s.string_end(s.at, c).min(end);
            let is_key = matches!(l.name, "JSON") && s.next_solid(e) == Some(b':');
            s.put(e, if is_key { Token::Name } else { Token::String });
            continue;
        }
        if c.is_ascii_digit() || c == b'.' && next.is_ascii_digit() {
            s.put(s.number_end(s.at).min(end), Token::Number);
            continue;
        }
        if l.kind == Kind::Css {
            css(state, s, c, next);
            continue;
        }
        if is_word(c) || c == b'$' && matches!(l.name, "JavaScript" | "TypeScript" | "Java") {
            let mut e = s.word_end(s.at + 1);
            // PowerShell's commands and Lisp-like names contain dashes.
            while l.name == "PowerShell" && s.b.get(e) == Some(&b'-') && s.b.get(e + 1).is_some_and(u8::is_ascii_alphabetic) {
                e = s.word_end(e + 1);
            }
            let w = &s.s[s.at..e];
            let low;
            let w = if l.any_case {
                low = w.to_lowercase();
                &low
            } else {
                w
            };
            let after = s.next_solid(e);
            let dotted = s.at > 0 && s.b[s.at - 1] == b'.';
            let t = if has(l.keywords, w) && !dotted {
                Token::Keyword
            } else if has(l.types, w) {
                Token::Type
            } else if after == Some(b'(') || declares(&s.s[..s.at]) || l.name == "Rust" && s.b.get(e) == Some(&b'!') && s.b.get(e + 1) != Some(&b'=') || l.name == "PowerShell" && w.contains('-') {
                Token::Function
            } else if !l.any_case && c.is_ascii_uppercase() && (w.len() == 1 || w.bytes().any(|c| c.is_ascii_lowercase())) {
                Token::Type
            } else {
                Token::Plain
            };
            s.put(e, t);
            continue;
        }
        let t = if b"+-*/=<>!&|^~?:%".contains(&c) { Token::Operator } else { Token::Plain };
        s.put(s.at + 1, t);
    }
}

fn css(state: &mut State, s: &mut Scan, c: u8, next: u8) {
    let depth = state.0 >> 8;
    let name = |i: usize| s.b[i..].iter().position(|c| !is_word(*c) && *c != b'-').map_or(s.b.len(), |n| i + n);
    match c {
        b'{' => {
            state.0 = (depth + 1) << 8;
            s.put(s.at + 1, Token::Plain);
        }
        b'}' => {
            state.0 = depth.saturating_sub(1) << 8;
            s.put(s.at + 1, Token::Plain);
        }
        b'@' => s.put(name(s.at + 1), Token::Keyword),
        b'#' if depth > 0 && next.is_ascii_hexdigit() => s.put(name(s.at + 1), Token::Number),
        b'.' | b'#' => s.put(name(s.at + 1), Token::Type),
        b'$' => s.put(name(s.at + 1), Token::Name),
        c if is_word(c) || c == b'-' => {
            let e = name(s.at).max(s.at + 1);
            // Inside braces a word before a colon is a property. Elsewhere it is part of a selector.
            let t = match s.next_solid(e) {
                Some(b':') if depth > 0 => Token::Name,
                Some(b'(') => Token::Function,
                _ if depth == 0 => Token::Keyword,
                _ => Token::Plain,
            };
            s.put(e, t);
        }
        _ => s.put(s.at + 1, if b">+~:*".contains(&c) { Token::Operator } else { Token::Plain }),
    }
}

fn markup(state: &mut State, s: &mut Scan) {
    let end = s.b.len();
    while s.at < end {
        match state.0 & 0xff {
            COMMENT => match s.find(s.at, "-->") {
                Some(e) => {
                    s.put(e + 3, Token::Comment);
                    state.0 = 0;
                }
                None => return s.put(end, Token::Comment),
            },
            k @ (SCRIPT | STYLE) => {
                let (tag, name) = if k == SCRIPT { ("</script", "js") } else { ("</style", "css") };
                let stop = s.s[s.at..].to_ascii_lowercase().find(tag).map(|i| s.at + i);
                let l = table::ALL.iter().find(|l| l.files.split(' ').any(|f| f == name)).unwrap();
                let mut inner = State(state.0 >> 8);
                code(l, &mut inner, s, stop.unwrap_or(end));
                match stop {
                    Some(_) => state.0 = 0,
                    None => {
                        state.0 = k | inner.0 << 8;
                        return;
                    }
                }
                if s.at < end && stop == Some(s.at) {
                    let e = s.find(s.at, ">").map_or(end, |e| e + 1);
                    s.put(e, Token::Name);
                }
            }
            TAG => {
                let which = state.0 >> 8;
                match s.b[s.at] {
                    b'>' => {
                        s.put(s.at + 1, Token::Name);
                        state.0 = which;
                    }
                    b'/' | b'?' => s.put(s.at + 1, Token::Name),
                    q @ (b'"' | b'\'') => {
                        let e = s.b[s.at + 1..].iter().position(|c| *c == q).map_or(end, |i| s.at + i + 2);
                        s.put(e, Token::String);
                    }
                    c if is_word(c) => {
                        let e = s.b[s.at..].iter().position(|c| !is_word(*c) && !b"-:.@".contains(c)).map_or(end, |i| s.at + i);
                        s.put(e, Token::Type);
                    }
                    _ => s.put(s.at + 1, Token::Plain),
                }
            }
            _ => {
                let Some(e) = s.find(s.at, "<") else {
                    entities(s, end);
                    return;
                };
                entities(s, e);
                if s.starts("<!--") {
                    s.put(s.at + 4, Token::Comment);
                    state.0 = COMMENT;
                } else if s.b.get(s.at + 1).is_some_and(|c| c.is_ascii_alphabetic() || b"/!?".contains(c)) {
                    let from = s.at + 1 + usize::from(b"/!?".contains(&s.b[s.at + 1]));
                    let e = s.b[from..].iter().position(|c| !is_word(*c) && !b"-:.".contains(c)).map_or(end, |i| from + i);
                    let tag = s.s[s.at + 1..e].to_ascii_lowercase();
                    s.put(e.max(s.at + 1), Token::Name);
                    state.0 = TAG
                        | match tag.as_str() {
                            "script" => SCRIPT << 8,
                            "style" => STYLE << 8,
                            _ => 0,
                        };
                } else {
                    s.put(s.at + 1, Token::Plain);
                }
            }
        }
    }
}

/// Text between tags, where `&amp;` and the like stand out.
fn entities(s: &mut Scan, end: usize) {
    while s.at < end {
        let Some(a) = s.find(s.at, "&").filter(|a| *a < end) else { return s.put(end, Token::Plain) };
        s.put(a, Token::Plain);
        let e = s.b[a + 1..end].iter().position(|c| !c.is_ascii_alphanumeric() && *c != b'#').map_or(end, |i| a + 1 + i);
        if s.b.get(e) == Some(&b';') && e < end {
            s.put(e + 1, Token::Number);
        } else {
            s.put(a + 1, Token::Plain);
        }
    }
}

/// Files made of names and values.
fn keyed(l: &Lang, state: &mut State, s: &mut Scan) {
    let end = s.b.len();
    let solid = s.b.iter().position(|c| !c.is_ascii_whitespace()).unwrap_or(end);
    if state.0 & 0xff == 0 && solid < end {
        s.put(solid, Token::Plain);
        let yaml = l.kind == Kind::Yaml;
        if !yaml && s.b[solid] == b'[' {
            let e = s.b[solid..].iter().rposition(|c| *c == b']').map_or(end, |i| solid + i + 1);
            s.put(e, Token::Heading);
        } else {
            while yaml && s.starts("- ") {
                s.put(s.at + 2, Token::Operator);
            }
            // The name ends at the first `=`, or at a colon with a space behind it.
            let from = s.at;
            let quoted = s.b.get(from).copied().filter(|c| matches!(c, b'"' | b'\'')).map(|q| s.string_end(from, q));
            let mark = (quoted.unwrap_or(from)..end).find(|&i| match s.b[i] {
                b':' => (yaml || l.name == "Properties") && s.b.get(i + 1).is_none_or(|c| c.is_ascii_whitespace()),
                b'=' => !yaml,
                _ => false,
            });
            let comment = l.line.iter().any(|w| s.starts(w));
            if let Some(m) = mark.filter(|_| !comment) {
                let hash = s.b[from..m].iter().position(|c| *c == b'#');
                if hash.is_none() {
                    s.put(m, Token::Name);
                    s.put(m + 1, Token::Operator);
                }
            }
        }
    }
    while s.at < end {
        // Plain values such as `C:\Program Files` aren't code, so only look at whole words.
        let at = s.at;
        code(l, state, s, end);
        if s.at == at {
            break;
        }
    }
}

fn prose(state: &mut State, s: &mut Scan) {
    let end = s.b.len();
    let trimmed = s.s.trim_start();
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        state.0 = if state.0 & 0xff == FENCE { 0 } else { FENCE };
        return s.put(end, Token::Meta);
    }
    if state.0 & 0xff == FENCE {
        return s.put(end, Token::String);
    }
    if trimmed.starts_with('#') && trimmed.trim_start_matches('#').starts_with(' ') {
        return s.put(end, Token::Heading);
    }
    if trimmed.starts_with('>') {
        return s.put(end, Token::Comment);
    }
    let lead = end - trimmed.len();
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if ["- ", "* ", "+ "].iter().any(|m| trimmed.starts_with(m)) {
        s.put(lead + 2, Token::Operator);
    } else if digits > 0 && trimmed[digits..].starts_with(". ") {
        s.put(lead + digits + 2, Token::Operator);
    }
    while s.at < end {
        let rest = &s.s[s.at..];
        let pair = |m: &str| rest.strip_prefix(m).and_then(|r| r.find(m)).filter(|e| *e > 0).map(|e| s.at + e + 2 * m.len());
        if let Some(e) = pair("`") {
            s.put(e, Token::String);
        } else if let Some(e) = pair("**").or_else(|| pair("__")) {
            s.put(e, Token::Strong);
        } else if rest.starts_with('[') || rest.starts_with("![") || rest.starts_with("http://") || rest.starts_with("https://") {
            let e = if rest.starts_with('h') { rest.find([' ', ')', '>']) } else { rest.find("](").and_then(|i| rest[i..].find(')').map(|j| i + j + 1)) };
            match e.or(rest.starts_with('h').then_some(rest.len())) {
                Some(e) => s.put(s.at + e, Token::Link),
                None => s.put(s.at + 1, Token::Plain),
            }
        } else {
            let step = rest.char_indices().skip(1).find(|(_, c)| matches!(c, '`' | '*' | '_' | '[' | '!' | 'h')).map_or(rest.len(), |(i, _)| i);
            s.put(s.at + step, Token::Plain);
        }
    }
}

/// Log lines: when, how bad, and the rest.
fn log(s: &mut Scan) {
    let end = s.b.len();
    // A date or time at the start, in whatever form it takes.
    let stamp = s.b.iter().take(40).position(|c| !(c.is_ascii_digit() || b"-:.,/TZ+[] ".contains(c))).unwrap_or(end.min(40));
    if s.b[..stamp].iter().filter(|c| c.is_ascii_digit()).count() >= 6 {
        s.put(stamp, Token::Comment);
    }
    while s.at < end {
        let c = s.b[s.at];
        if is_word(c) {
            let e = s.word_end(s.at);
            let t = match s.s[s.at..e].to_ascii_uppercase().as_str() {
                "ERROR" | "FATAL" | "CRITICAL" | "PANIC" | "SEVERE" | "ERR" | "FAILED" | "EXCEPTION" => Token::Removed,
                "WARN" | "WARNING" | "WRN" => Token::Number,
                "INFO" | "NOTICE" | "INF" => Token::Name,
                "DEBUG" | "TRACE" | "VERBOSE" | "DBG" | "TRC" => Token::Comment,
                "OK" | "SUCCESS" | "PASSED" => Token::Added,
                w if w.bytes().all(|c| c.is_ascii_digit()) => Token::Number,
                _ => Token::Plain,
            };
            s.put(e, t);
        } else if c == b'"' {
            s.put(s.string_end(s.at, c), Token::String);
        } else {
            s.put(s.at + 1, Token::Plain);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(ext: &str, text: &str) -> Vec<(String, Token)> {
        let l = lang(ext, "", "").unwrap();
        let mut st = State::default();
        let mut all = Vec::new();
        for t in text.lines() {
            let mut out = Vec::new();
            line(l, &mut st, t, &mut out);
            let mut at = 0;
            for (e, k) in &out {
                assert!(*e as usize > at, "{t}");
                all.push((t[at..*e as usize].trim().to_string(), *k));
                at = *e as usize;
            }
            assert_eq!(at, t.len(), "covers the whole line: {t}");
        }
        all.retain(|a| !a.0.is_empty());
        all
    }
    fn is(v: &[(String, Token)], text: &str, k: Token) {
        assert!(v.iter().any(|a| a.0 == text && a.1 == k), "{text} should be {k:?} in {v:?}");
    }

    #[test]
    fn nested_comment_across_lines() {
        for ext in ["rs", "swift"] {
            let v = show(ext, "/* outer /* inner\n*/ still inside */\nlet x = 1");
            is(&v, "*/ still inside */", Token::Comment);
            is(&v, "let", Token::Keyword);
        }
    }

    #[test]
    fn code_in_several_languages() {
        let v = show("rs", "#[derive(Debug)]\npub fn go<'a>(x: &'a str) -> Option<u8> { let c = 'x'; /* a /* b */ c\n still */ println!(\"é {}\", 1.5e-3) } // end");
        is(&v, "#[derive(Debug)]", Token::Meta);
        is(&v, "pub", Token::Keyword);
        is(&v, "go", Token::Function);
        is(&v, "'a", Token::Type);
        is(&v, "'x'", Token::String);
        is(&v, "still */", Token::Comment);
        is(&v, "\"é {}\"", Token::String);
        is(&v, "1.5e-3", Token::Number);
        is(&v, "// end", Token::Comment);
        let v = show("py", "@cache\ndef f(a): # hi\n  '''doc\n  more''' + \"x\"");
        is(&v, "@cache", Token::Meta);
        is(&v, "more'''", Token::String);
        is(&v, "# hi", Token::Comment);
        let v = show("c", "#include <stdio.h>\nint main(void) { return 0; }");
        is(&v, "#include", Token::Meta);
        is(&v, "int", Token::Type);
        let v = show("sh", "echo $HOME ${X} # note\ngit commit --message=a#b");
        is(&v, "$HOME", Token::Name);
        is(&v, "# note", Token::Comment);
        assert!(!v.iter().any(|a| a.0.contains("#b") && a.1 == Token::Comment));
        let v = show("sql", "SELECT * FROM t -- all");
        is(&v, "SELECT", Token::Keyword);
        let v = show("ps1", "Get-ChildItem $env:TEMP | Where-Object { $_.Length -gt 5 }");
        is(&v, "Get-ChildItem", Token::Function);
    }

    #[test]
    fn data_and_markup() {
        let v = show("json", "{\"name\": \"x\", \"n\": -1.5, \"ok\": true}");
        is(&v, "\"name\"", Token::Name);
        is(&v, "\"x\"", Token::String);
        is(&v, "true", Token::Keyword);
        let v = show("yaml", "# top\nkey: value\n- url: https://a.b/c#d\n  on: true");
        is(&v, "key", Token::Name);
        is(&v, "url", Token::Name);
        is(&v, "# top", Token::Comment);
        let v = show("toml", "[a.b]\nx = \"y\" # z\nn = 12");
        is(&v, "[a.b]", Token::Heading);
        is(&v, "x", Token::Name);
        is(&v, "12", Token::Number);
        let v = show("html", "<!-- a\nb --><p class=\"x\">Hi &amp; bye</p><script>let a = 1;\nlet b = '</b>';</script><i>");
        is(&v, "b -->", Token::Comment);
        is(&v, "\"x\"", Token::String);
        is(&v, "&amp;", Token::Number);
        is(&v, "let", Token::Keyword);
        is(&v, "</script><i>", Token::Name);
        let v = show("css", "a.b:hover { color: #fff; margin: 1.5em } @media (x) { p { top: 0 } }");
        is(&v, "color", Token::Name);
        is(&v, "#fff", Token::Number);
        is(&v, "@media", Token::Keyword);
        let v = show("md", "# Title\nsome **bold** and `code` [a](b)\n```rs\nlet x;\n```\ntext");
        is(&v, "# Title", Token::Heading);
        is(&v, "**bold**", Token::Strong);
        is(&v, "let x;", Token::String);
        is(&v, "text", Token::Plain);
        let v = show("log", "2026-12-27 10:20:30,123 ERROR disk is full");
        is(&v, "ERROR", Token::Removed);
    }

    #[test]
    fn finding_the_language() {
        assert_eq!(lang("rs", "main.rs", "").unwrap().name, "Rust");
        assert_eq!(lang("", "Makefile", "").unwrap().name, "Makefile");
        assert_eq!(lang("dev", "Dockerfile.dev", "").unwrap().name, "Dockerfile");
        assert_eq!(lang("", "run", "#!/usr/bin/env python3").unwrap().name, "Python");
        assert!(lang("bin", "a.bin", "").is_none());
    }

    /// Whatever is in a file, reading it must neither crash nor get stuck.
    #[test]
    fn anything_goes() {
        let bits = ["\"", "'", "`", "/*", "*/", "//", "#", "<", ">", "<!--", "-->", "é", "夏", "\\", "$", "{", "}", "@", "1", "e", "-", "+", "&", ";", "[", "]", "=", ":", " ", "a", "Z", "\"\"\"", "```", "<script>", "</script>", "<style>", "**", "](", "0x", "."];
        let mut seed = 7u32;
        for l in table::ALL {
            let mut st = State::default();
            for _ in 0..400 {
                let mut t = String::new();
                for _ in 0..12 {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    t.push_str(bits[(seed >> 16) as usize % bits.len()]);
                }
                let mut out = Vec::new();
                line(l, &mut st, &t, &mut out);
                let mut at = 0;
                for (e, _) in out {
                    assert!(e as usize >= at && t.is_char_boundary(e as usize), "{}: {t}", l.name);
                    at = e as usize;
                }
                assert_eq!(at, t.len());
            }
        }
    }
}
