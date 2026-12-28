//! Reads Markdown into a tree, for drawing notes and previews and for making web pages.

use serde::{Deserialize, Serialize};

/// A part of a document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Block {
    Heading(u8, Vec<Span>),
    Para(Vec<Span>),
    Code { lang: String, text: String },
    Quote(Vec<Block>),
    /// Numbered lists have a first number.
    List { start: Option<u32>, items: Vec<Item> },
    /// The first row is the heading.
    Table { align: Vec<Align>, rows: Vec<Vec<Vec<Span>>> },
    Rule,
    /// Web page code, as it was written.
    Html(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Whether it is ticked, for a to-do.
    pub done: Option<bool>,
    /// The line it starts on, counted from 0, so a tick can be put into the text.
    pub line: usize,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// A stretch of text that looks the same throughout.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
    /// Where the picture is. `text` then describes it.
    pub image: Option<String>,
    /// The line ends here.
    pub stop: bool,
}

type Line<'a> = (usize, &'a str);
type Links = std::collections::HashMap<String, String>;

pub fn parse(text: &str) -> Vec<Block> {
    let tabs = text.replace('\t', "    ");
    let mut links = Links::new();
    let mut lines: Vec<Line> = Vec::new();
    // Settings that some programs put at the top aren't part of the text.
    let front = tabs.starts_with("---\n").then(|| tabs.lines().skip(1).position(|l| l.trim_end() == "---")).flatten().map_or(0, |n| n + 2);
    for (i, l) in tabs.lines().enumerate().skip(front) {
        // `[name]: address` says where links with this name go.
        if let Some((name, to)) = l.trim_start().strip_prefix('[').and_then(|l| l.split_once("]:")) {
            let to = to.split_whitespace().next().unwrap_or("");
            if !name.is_empty() && !to.is_empty() && !name.starts_with('^') && !name.contains(']') {
                links.insert(name.to_lowercase(), to.trim_matches(['<', '>']).to_string());
                continue;
            }
        }
        lines.push((i, l));
    }
    blocks(&lines, &links, 0)
}

fn indent(l: &str) -> usize {
    l.len() - l.trim_start_matches(' ').len()
}
fn fence(l: &str) -> Option<(char, usize)> {
    let t = l.trim_start();
    let c = t.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let n = t.chars().take_while(|a| *a == c).count();
    (n >= 3 && indent(l) < 4 && !(c == '`' && t[n..].contains('`'))).then_some((c, n))
}
fn heading(l: &str) -> Option<(u8, &str)> {
    let t = l.trim();
    let n = t.bytes().take_while(|b| *b == b'#').count();
    let rest = &t[n..];
    ((1..=6).contains(&n) && indent(l) < 4 && (rest.is_empty() || rest.starts_with(' '))).then(|| {
        let r = rest.trim();
        let cut = r.trim_end_matches('#');
        (n as u8, if cut.is_empty() || cut.ends_with(' ') { cut.trim_end() } else { r })
    })
}
fn is_rule(l: &str) -> bool {
    let t: String = l.chars().filter(|c| *c != ' ').collect();
    t.len() >= 3 && indent(l) < 4 && ['-', '*', '_'].iter().any(|c| t.chars().all(|a| a == *c))
}
/// The marker of a list item: its number, and where its text starts.
fn bullet(l: &str) -> Option<(Option<u32>, char, usize)> {
    let lead = indent(l);
    let t = &l[lead..];
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    let mark = t[digits..].chars().next()?;
    let ok = if digits == 0 { matches!(mark, '-' | '*' | '+') } else { digits < 10 && matches!(mark, '.' | ')') };
    let after = &t[digits + mark.len_utf8()..];
    if !ok {
        return None;
    }
    if !after.is_empty() && !after.starts_with(' ') {
        return None;
    }
    let gap = indent(after);
    // Text that starts further in is code inside the item.
    let gap = if after.trim().is_empty() || gap > 4 { 1 } else { gap };
    Some(((digits > 0).then(|| t[..digits].parse().unwrap_or(1)), mark, lead + digits + 1 + gap))
}
fn cells(l: &str) -> Vec<String> {
    let t = l.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let mut out = vec![String::new()];
    let mut code = false;
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                chars.next();
                out.last_mut().unwrap().push('|');
            }
            '`' => {
                code = !code;
                out.last_mut().unwrap().push(c);
            }
            '|' if !code => out.push(String::new()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    if out.len() > 1 && out.last().is_some_and(|c| c.trim().is_empty()) {
        out.pop();
    }
    out.iter().map(|c| c.trim().to_string()).collect()
}
fn divider(l: &str) -> Option<Vec<Align>> {
    if !l.contains('-') || !l.contains('|') && !l.contains(':') {
        return None;
    }
    cells(l)
        .iter()
        .map(|c| {
            let mid = c.trim_matches(':');
            (!mid.is_empty() && mid.bytes().all(|b| b == b'-')).then_some(match (c.starts_with(':'), c.ends_with(':')) {
                (true, true) => Align::Center,
                (false, true) => Align::Right,
                _ => Align::Left,
            })
        })
        .collect()
}
fn is_html(l: &str) -> bool {
    let t = l.trim_start();
    let t = t.strip_prefix("</").or(t.strip_prefix('<')).unwrap_or("");
    let name: String = t.chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
    t.starts_with("!--") || !name.is_empty() && "p div br hr img h1 h2 h3 h4 h5 h6 table thead tbody tr td th ul ol li a center details summary picture source video section article header footer nav pre blockquote kbd sup sub b i em strong span".split(' ').any(|n| n == name)
}
/// Whether a line starts something of its own, even right below a paragraph.
fn breaks(l: &str) -> bool {
    l.trim().is_empty() || heading(l).is_some() || fence(l).is_some() || is_rule(l) || indent(l) < 4 && (l.trim_start().starts_with('>') || bullet(l).is_some_and(|(n, _, _)| n.is_none_or(|n| n == 1)))
}

fn blocks(lines: &[Line], links: &Links, depth: u32) -> Vec<Block> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let (_, l) = lines[i];
        if l.trim().is_empty() {
            i += 1;
        } else if let Some((c, n)) = fence(l) {
            let lead = indent(l);
            let lang = l.trim_start()[n..].trim().split([' ', ',', '{']).next().unwrap_or("").to_lowercase();
            let mut text = String::new();
            i += 1;
            while i < lines.len() && !fence(lines[i].1).is_some_and(|(a, m)| a == c && m >= n && lines[i].1.trim().chars().all(|a| a == c)) {
                let l = lines[i].1;
                text.push_str(&l[indent(l).min(lead)..]);
                text.push('\n');
                i += 1;
            }
            i += 1;
            out.push(Block::Code { lang, text: text.trim_end_matches('\n').into() });
        } else if indent(l) >= 4 {
            let mut text = String::new();
            while i < lines.len() && (indent(lines[i].1) >= 4 || lines[i].1.trim().is_empty()) {
                text.push_str(lines[i].1.get(4..).unwrap_or(""));
                text.push('\n');
                i += 1;
            }
            out.push(Block::Code { lang: String::new(), text: text.trim_end().into() });
        } else if let Some((n, t)) = heading(l) {
            out.push(Block::Heading(n, spans(t, links)));
            i += 1;
        } else if is_rule(l) {
            out.push(Block::Rule);
            i += 1;
        } else if l.trim_start().starts_with('>') && depth < 12 {
            let mut inner: Vec<Line> = Vec::new();
            while i < lines.len() {
                let (n, l) = lines[i];
                match l.trim_start().strip_prefix('>') {
                    Some(r) => inner.push((n, r.strip_prefix(' ').unwrap_or(r))),
                    // The rest of a paragraph may leave the marks out.
                    None if !breaks(l) && inner.last().is_some_and(|p| !p.1.trim().is_empty()) => inner.push((n, l)),
                    None => break,
                }
                i += 1;
            }
            out.push(Block::Quote(blocks(&inner, links, depth + 1)));
        } else if let Some((start, mark, _)) = bullet(l).filter(|_| depth < 12) {
            let mut items = Vec::new();
            while let Some((_, m, text)) = lines.get(i).and_then(|l| bullet(l.1)) {
                if m != mark || indent(lines[i].1) >= 4 && items.is_empty() {
                    break;
                }
                let line = lines[i].0;
                let mut inner: Vec<Line> = vec![(line, lines[i].1.get(text..).unwrap_or(""))];
                i += 1;
                while i < lines.len() {
                    let (n, l) = lines[i];
                    if l.trim().is_empty() {
                        // A gap only belongs to the item when more of it follows.
                        let more = lines[i..].iter().find(|l| !l.1.trim().is_empty());
                        if !more.is_some_and(|m| indent(m.1) >= text) {
                            break;
                        }
                        inner.push((n, ""));
                    } else if indent(l) >= text {
                        inner.push((n, &l[text..]));
                    } else if !breaks(l) && bullet(l).is_none() && inner.last().is_some_and(|p| !p.1.trim().is_empty()) {
                        inner.push((n, l.trim_start()));
                    } else {
                        break;
                    }
                    i += 1;
                }
                let first = inner[0].1;
                let done = match first.get(..4) {
                    Some("[ ] ") => Some(false),
                    Some("[x] " | "[X] ") => Some(true),
                    _ if first.trim_end() == "[ ]" => Some(false),
                    _ => None,
                };
                if done.is_some() {
                    inner[0].1 = first.get(4..).unwrap_or("");
                }
                items.push(Item { done, line, blocks: blocks(&inner, links, depth + 1) });
                while i + 1 < lines.len() && lines[i].1.trim().is_empty() && bullet(lines[i + 1].1).is_some_and(|b| b.1 == mark) {
                    i += 1;
                }
            }
            if items.is_empty() {
                out.push(Block::Para(spans(l.trim(), links)));
                i += 1;
            } else {
                out.push(Block::List { start, items });
            }
        } else if let Some(align) = lines.get(i + 1).and_then(|n| divider(n.1)).filter(|a| l.contains('|') && a.len() == cells(l).len()) {
            let width = align.len();
            let mut rows = vec![cells(l)];
            i += 2;
            while i < lines.len() && lines[i].1.contains('|') && !breaks(lines[i].1) {
                rows.push(cells(lines[i].1));
                i += 1;
            }
            let rows = rows.into_iter().map(|mut r| {
                r.resize(width, String::new());
                r.iter().map(|c| spans(c, links)).collect()
            });
            out.push(Block::Table { align, rows: rows.collect() });
        } else if is_html(l) {
            let mut text = String::new();
            while i < lines.len() && !lines[i].1.trim().is_empty() {
                text.push_str(lines[i].1);
                text.push('\n');
                i += 1;
            }
            out.push(Block::Html(text));
        } else {
            let mut text = String::from(l.trim_start());
            let mut level = 0;
            i += 1;
            while i < lines.len() {
                let t = lines[i].1.trim();
                // A line of `=` or `-` below makes it a heading.
                if !t.is_empty() && indent(lines[i].1) < 4 && (t.bytes().all(|b| b == b'=') || t.bytes().all(|b| b == b'-')) {
                    level = if t.starts_with('=') { 1 } else { 2 };
                    i += 1;
                    break;
                }
                if breaks(lines[i].1) {
                    break;
                }
                text.push('\n');
                text.push_str(lines[i].1.trim_start());
                i += 1;
            }
            let s = spans(text.trim_end(), links);
            out.push(if level > 0 { Block::Heading(level, s) } else { Block::Para(s) });
        }
    }
    out
}

/// Text with its marks, on one or more lines.
pub fn spans(text: &str, links: &Links) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    inline(text, &Span::default(), links, &mut out, 0);
    out.retain(|s| !s.text.is_empty() || s.image.is_some() || s.stop);
    out
}

fn add(out: &mut Vec<Span>, look: &Span, c: &str) {
    match out.last_mut() {
        Some(l) if !l.stop && l.image.is_none() && (l.bold, l.italic, l.strike, l.code, &l.link) == (look.bold, look.italic, look.strike, look.code, &look.link) => l.text.push_str(c),
        _ => out.push(Span { text: c.into(), ..look.clone() }),
    }
}

fn inline(s: &str, look: &Span, links: &Links, out: &mut Vec<Span>, depth: u32) {
    let mut at = 0;
    let before = |at: usize| s[..at].chars().next_back();
    while at < s.len() {
        let rest = &s[at..];
        let c = rest.chars().next().unwrap();
        let mut took = c.len_utf8();
        match c {
            '\\' => match rest[1..].chars().next() {
                Some('\n') => {
                    stop(out, look);
                    took = 2;
                }
                Some(n) if n.is_ascii_punctuation() => {
                    add(out, look, &rest[1..2]);
                    took = 2;
                }
                _ => add(out, look, "\\"),
            },
            '\n' => {
                // Two spaces at the end of a line mean a real break.
                if s[..at].ends_with("  ") {
                    if let Some(l) = out.last_mut() {
                        l.text.truncate(l.text.trim_end().len());
                    }
                    stop(out, look);
                } else {
                    add(out, look, " ");
                }
            }
            '`' => {
                let n = rest.bytes().take_while(|b| *b == b'`').count();
                let mark = &rest[..n];
                let close = rest[n..].match_indices(mark).map(|(i, _)| i).find(|&i| !rest[n + i + n..].starts_with('`') && !rest[n..n + i].ends_with('`'));
                match close {
                    Some(e) => {
                        let t = rest[n..n + e].replace('\n', " ");
                        let t = if t.starts_with(' ') && t.ends_with(' ') && !t.trim().is_empty() { &t[1..t.len() - 1] } else { &t };
                        add(out, &Span { code: true, ..look.clone() }, t);
                        took = e + 2 * n;
                    }
                    None => {
                        add(out, look, mark);
                        took = n;
                    }
                }
            }
            '*' | '_' | '~' if depth < 12 => {
                let run = rest.chars().take_while(|a| *a == c).count();
                let inside = c == '_' && before(at).is_some_and(char::is_alphanumeric);
                let opens = !inside && rest[run..].chars().next().is_some_and(|n| !n.is_whitespace());
                let width = if c == '~' { 2 } else { run.min(3) };
                let found = (1..=width).rev().filter(|w| c != '~' || *w == 2 && run >= 2).find_map(|w| close(rest, c, w).filter(|_| opens).map(|e| (w, e)));
                match found {
                    Some((w, e)) => {
                        let mut l = look.clone();
                        match (c, w) {
                            ('~', _) => l.strike = true,
                            (_, 1) => l.italic = true,
                            (_, 2) => l.bold = true,
                            _ => {
                                l.bold = true;
                                l.italic = true;
                            }
                        }
                        inline(&rest[w..e], &l, links, out, depth + 1);
                        took = e + w;
                    }
                    None => {
                        add(out, look, &rest[..run]);
                        took = run;
                    }
                }
            }
            '!' | '[' if depth < 12 && (c == '[' || rest.starts_with("![")) => {
                let from = if c == '!' { 2 } else { 1 };
                match link(&rest[from..], links) {
                    Some((label, to, used)) => {
                        if c == '!' {
                            out.push(Span { text: label.into(), image: Some(to), ..look.clone() });
                        } else {
                            inline(label, &Span { link: Some(to), ..look.clone() }, links, out, depth + 1);
                        }
                        took = from + used;
                    }
                    None => {
                        add(out, look, &rest[..from]);
                        took = from;
                    }
                }
            }
            '<' => {
                let end = rest.find('>');
                let inner = end.map(|e| &rest[1..e]).unwrap_or("");
                let tag = inner.trim_start_matches('/').split([' ', '/']).next().unwrap_or("").to_lowercase();
                if inner.starts_with("http://") || inner.starts_with("https://") || inner.contains('@') && !inner.contains(' ') && !inner.contains('=') {
                    let to = if inner.starts_with("http") { inner.to_string() } else { format!("mailto:{inner}") };
                    add(out, &Span { link: Some(to), ..look.clone() }, inner);
                    took = inner.len() + 2;
                } else if tag == "br" {
                    stop(out, look);
                    took = inner.len() + 2;
                } else if end.is_some() && !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    // Other tags carry no text of their own.
                    took = inner.len() + 2;
                } else {
                    add(out, look, "<");
                }
            }
            '&' => {
                let named = rest[1..].find(';').filter(|e| *e < 12).and_then(|e| Some((entity(&rest[1..1 + e])?, e + 2)));
                match named {
                    Some((c, used)) => {
                        add(out, look, c.encode_utf8(&mut [0; 4]));
                        took = used;
                    }
                    None => add(out, look, "&"),
                }
            }
            'h' if look.link.is_none() && !before(at).is_some_and(char::is_alphanumeric) && (rest.starts_with("https://") || rest.starts_with("http://")) => {
                let e = rest.find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '|')).unwrap_or(rest.len());
                let mut u = rest[..e].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '*', '_']);
                if u.ends_with(')') && !u.contains('(') {
                    u = &u[..u.len() - 1];
                }
                add(out, &Span { link: Some(u.into()), ..look.clone() }, u);
                took = u.len();
            }
            _ => {
                let e = rest.char_indices().skip(1).find(|(_, c)| matches!(c, '\\' | '\n' | '`' | '*' | '_' | '~' | '!' | '[' | '<' | '&' | 'h')).map_or(rest.len(), |(i, _)| i);
                add(out, look, &rest[..e]);
                took = e;
            }
        }
        at += took;
    }
}

fn stop(out: &mut Vec<Span>, look: &Span) {
    out.push(Span { stop: true, ..look.clone() });
}

/// Where the mark at the start of `s`, `w` characters wide, is closed again.
fn close(s: &str, c: char, w: usize) -> Option<usize> {
    let mark = &s[..w];
    let mut i = w;
    let b = s.as_bytes();
    while i < s.len() {
        match b[i] {
            b'\\' => i += 1,
            b'`' => {
                // Marks inside code don't count.
                let n = b[i..].iter().take_while(|b| **b == b'`').count();
                if let Some(e) = s[i + n..].find(&s[i..i + n]) {
                    i += e + 2 * n - 1;
                }
            }
            x if x == c as u8 => {
                let run = b[i..].iter().take_while(|b| **b == x).count();
                let after = s[i + run..].chars().next();
                let tight = !s[..i].ends_with(char::is_whitespace) && i > w;
                if s[i..].starts_with(mark) && tight && (run == w || run > w && run != 2) && !(c == '_' && after.is_some_and(char::is_alphanumeric)) {
                    return Some(i + run - w);
                }
                i += run - 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Reads `label](address)`, `label][name]` or `name]`. Returns the label, the address and how much
/// that took.
fn link<'a>(s: &'a str, links: &Links) -> Option<(&'a str, String, usize)> {
    let mut open = 0;
    let end = s.char_indices().find_map(|(i, c)| {
        match c {
            '[' => open += 1,
            ']' if open == 0 => return Some(i),
            ']' => open -= 1,
            _ => {}
        }
        None
    })?;
    let label = &s[..end];
    let rest = &s[end + 1..];
    if let Some(r) = rest.strip_prefix('(') {
        let mut open = 0;
        let e = r.char_indices().find_map(|(i, c)| {
            match c {
                '(' => open += 1,
                ')' if open == 0 => return Some(i),
                ')' => open -= 1,
                _ => {}
            }
            None
        })?;
        // A title may follow the address.
        let to = r[..e].trim();
        let to = match to.strip_prefix('<') {
            Some(t) => t.split('>').next().unwrap_or(""),
            None => to.split(" \"").next().unwrap_or("").split(" '").next().unwrap_or(""),
        };
        return Some((label, to.trim().into(), end + e + 3));
    }
    let named = rest.strip_prefix('[').and_then(|r| r.split_once(']')).map(|r| r.0);
    let name = named.filter(|n| !n.is_empty()).unwrap_or(label);
    let to = links.get(&name.to_lowercase())?;
    Some((label, to.clone(), end + 1 + named.map_or(0, |n| n.len() + 2)))
}

/// The character behind `&name;` in web pages.
pub fn entity(name: &str) -> Option<char> {
    if let Some(n) = name.strip_prefix('#') {
        let n = match n.strip_prefix(['x', 'X']) {
            Some(h) => u32::from_str_radix(h, 16).ok()?,
            None => n.parse().ok()?,
        };
        return char::from_u32(n).filter(|c| *c != '\0');
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "hellip" => '…',
        "mdash" => '—',
        "ndash" => '–',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "bull" => '•',
        "middot" => '·',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "deg" => '°',
        "times" => '×',
        "divide" => '÷',
        "plusmn" => '±',
        "frac12" => '½',
        "sect" => '§',
        "para" => '¶',
        "larr" => '←',
        "rarr" => '→',
        "uarr" => '↑',
        "darr" => '↓',
        "shy" => '\u{ad}',
        "zwj" => '\u{200d}',
        "zwnj" => '\u{200c}',
        "auml" => 'ä',
        "ouml" => 'ö',
        "uuml" => 'ü',
        "Auml" => 'Ä',
        "Ouml" => 'Ö',
        "Uuml" => 'Ü',
        "szlig" => 'ß',
        "eacute" => 'é',
        "egrave" => 'è',
        "agrave" => 'à',
        "ccedil" => 'ç',
        "ntilde" => 'ñ',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &[Span]) -> String {
        s.iter()
            .map(|s| {
                let t = s.text.clone();
                let t = if s.code { format!("`{t}`") } else { t };
                let t = if s.bold { format!("B({t})") } else { t };
                let t = if s.italic { format!("I({t})") } else { t };
                let t = if s.strike { format!("S({t})") } else { t };
                let t = s.image.as_ref().map(|i| format!("IMG({t} {i})")).unwrap_or(t);
                let t = s.link.as_ref().map(|l| format!("L({t} {l})")).unwrap_or(t);
                if s.stop { "/".into() } else { t }
            })
            .collect()
    }
    fn p(s: &str) -> String {
        match &parse(s)[..] {
            [Block::Para(s)] => text(s),
            b => panic!("{b:?}"),
        }
    }

    #[test]
    fn marks() {
        assert_eq!(p("a **b *c* d** e"), "a B(b )I(B(c))B( d) e");
        assert_eq!(p("snake_case_name and _it_ and 2 * 3 * 4"), "snake_case_name and I(it) and 2 * 3 * 4");
        assert_eq!(p("***x*** ~~y~~ ~z"), "I(B(x)) S(y) ~z");
        assert_eq!(p("`a*b*` ``c`d``"), "`a*b*` `c`d`");
        assert_eq!(p("one\ntwo  \nthree\\\nfour"), "one two/three/four");
        assert_eq!(p("\\*no\\* &amp; &#233; &nope;"), "*no* & é &nope;");
        assert_eq!(p("[a **b**](http://x.y/(z) \"t\") ![pic](i.png)"), "L(a  http://x.y/(z))L(B(b) http://x.y/(z)) IMG(pic i.png)");
        assert_eq!(p("see https://a.b/c. or <https://d.e>"), "see L(https://a.b/c https://a.b/c). or L(https://d.e https://d.e)");
        assert_eq!(p("[x][Y] and [y]\n\n[y]: http://z"), "L(x http://z) and L(y http://z)");
        assert_eq!(p("not [a link] here"), "not [a link] here");
        assert_eq!(p("a<br>b <kbd>Ctrl</kbd>"), "a/b Ctrl");
    }

    #[test]
    fn structure() {
        let b = parse("# One #\n\nTwo\n---\n\n> quote\n> - in\n\n```rs\nfn a() {}\n\n```\n***\n    code");
        assert!(matches!(&b[0], Block::Heading(1, s) if text(s) == "One"));
        assert!(matches!(&b[1], Block::Heading(2, s) if text(s) == "Two"));
        assert!(matches!(&b[2], Block::Quote(q) if q.len() == 2 && matches!(&q[1], Block::List { .. })));
        assert!(matches!(&b[3], Block::Code { lang, text } if lang == "rs" && text == "fn a() {}"));
        assert!(matches!(&b[4], Block::Rule));
        assert!(matches!(&b[5], Block::Code { text, .. } if text == "code"));
        assert_eq!(b.len(), 6);
    }

    #[test]
    fn lists() {
        let b = parse("- [ ] milk\n- [x] eggs\n  more\n\n  - inner\n- last\n\n3. three\n4. four\n\nend");
        let Block::List { start: None, items } = &b[0] else { panic!("{b:?}") };
        assert_eq!(items.iter().map(|i| (i.done, i.line)).collect::<Vec<_>>(), [(Some(false), 0), (Some(true), 1), (None, 5)]);
        assert!(matches!(&items[1].blocks[..], [Block::Para(p), Block::List { .. }] if text(p) == "eggs more"));
        assert!(matches!(&b[1], Block::List { start: Some(3), items } if items.len() == 2));
        assert!(matches!(&b[2], Block::Para(_)));
    }

    #[test]
    fn tables() {
        let b = parse("| a | b \\| c |\n|:--|--:|\n| 1 | `x|y` | extra |\n| 2 |\n\nafter");
        let Block::Table { align, rows } = &b[0] else { panic!("{b:?}") };
        assert_eq!(align, &[Align::Left, Align::Right]);
        let rows: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|c| text(c)).collect()).collect();
        assert_eq!(rows, [["a", "b | c"], ["1", "`x|y`"], ["2", ""]]);
        assert_eq!(b.len(), 2);
        assert!(matches!(&parse("a | b\nnot a table")[..], [Block::Para(_)]));
    }

    #[test]
    fn odd_documents() {
        assert!(matches!(&parse("---\ntitle: x\n---\nhi")[..], [Block::Para(_)]));
        assert!(matches!(&parse("<p align=\"center\">\n<img src=\"a.png\">\n</p>\n\nhi")[..], [Block::Html(_), Block::Para(_)]));
        assert!(parse("").is_empty());
        // Deep nesting and broken marks must end, and quickly.
        parse(&">".repeat(5000));
        parse(&"- ".repeat(3000));
        parse(&"*_~`[".repeat(2000));
        parse(&"[".repeat(3000));
        parse("```\nnever closed");
        parse("é*ü**夏`");
    }
}
