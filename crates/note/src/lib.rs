//! Formatting and list edits for notes. Source line numbers stay stable when rendering.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Block {
    Text,
    Head(u8),
    Bullet,
    Number(u32),
    Todo(bool),
    Quote,
    Code,
    Rule,
    Blank,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Look {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Span {
    pub text: String,
    pub look: Look,
    pub link: Option<String>,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Line {
    pub at: usize,
    pub block: Block,
    pub depth: u8,
    pub spans: Vec<Span>,
} // `at` = line number in the source, from 0

struct Prefix<'a> {
    block: Block,
    indent: &'a str,
    body: &'a str,
    next: String,
    check: Option<usize>,
}
fn prefix(line: &str) -> Prefix<'_> {
    let s = line.trim_start_matches([' ', '\t']);
    let indent = &line[..line.len() - s.len()];
    let mut p = Prefix {
        block: Block::Text,
        indent,
        body: line,
        next: String::new(),
        check: None,
    };
    if s.is_empty() {
        p.block = Block::Blank;
        p.body = "";
        return p;
    }
    if matches!(s.trim_end(), "---" | "***" | "___") {
        p.block = Block::Rule;
        p.body = "";
        return p;
    }
    for (i, h) in ["# ", "## ", "### "].iter().enumerate() {
        if let Some(body) = s.strip_prefix(h) {
            p.block = Block::Head(i as u8 + 1);
            p.body = body;
            return p;
        }
    }
    let todo = s.strip_prefix("- ").unwrap_or(s);
    if matches!(todo.as_bytes(), [b'[', b' ' | b'x' | b'X', b']', ..])
        && (todo.len() == 3 || todo[3..].starts_with([' ', '\t']))
    {
        p.block = Block::Todo(todo.as_bytes()[1] != b' ');
        p.check = Some(line.len() - todo.len() + 1);
        p.body = todo[3..].trim_start_matches([' ', '\t']);
        p.next = if todo.len() == s.len() {
            "[ ] "
        } else {
            "- [ ] "
        }
        .into();
    } else if let Some(quoted) = s.strip_prefix('>') {
        p.block = Block::Quote;
        p.next = "> ".into();
        p.body = quoted.strip_prefix(' ').unwrap_or(quoted)
    } else if matches!(s.as_bytes(), [b'-' | b'+' | b'*', b' ' | b'\t', ..]) {
        p.block = Block::Bullet;
        p.next = s[..2].into();
        p.body = &s[2..]
    } else {
        let n = s.bytes().take_while(u8::is_ascii_digit).count();
        if matches!(&s.as_bytes()[n..], [b'.' | b')', b' ' | b'\t', ..]) {
            if let Ok(v) = s[..n].parse::<u32>() {
                p.block = Block::Number(v);
                p.next = format!("{}{}", v.saturating_add(1), &s[n..n + 2]);
                p.body = &s[n + 2..]
            }
        }
    }
    p
}
const FENCE: &str = "\x60\x60\x60";
fn source(text: &str) -> impl Iterator<Item = (usize, &str, bool)> {
    let mut fenced = false;
    let mut start = 0;
    text.split_inclusive('\n').map(move |raw| {
        let line = raw.trim_end_matches(['\r', '\n']);
        let fence = line.trim_start().starts_with(FENCE);
        let code = fenced || fence;
        fenced ^= fence;
        let pos = start;
        start += raw.len();
        (pos, line, code)
    })
}
fn push(out: &mut Vec<Span>, s: &str, look: Look, link: Option<&str>) {
    if s.is_empty() {
        return;
    }
    if let Some(last) = out
        .last_mut()
        .filter(|v| v.look == look && v.link.as_deref() == link)
    {
        last.text.push_str(s);
    } else {
        out.push(Span {
            text: s.into(),
            look,
            link: link.map(String::from),
        })
    }
}
fn url_len(s: &str) -> usize {
    let mut stack = Vec::new();
    let mut end = 0;
    for (i, c) in s.char_indices() {
        match c {
            c if c.is_whitespace() || "<>\"".contains(c) => break,
            '(' | '[' | '{' => stack.push(c),
            ')' | ']' | '}' => {
                if stack.pop()
                    != Some(match c {
                        ')' => '(',
                        ']' => '[',
                        _ => '{',
                    })
                {
                    break;
                }
            }
            _ => (),
        }
        end = i + c.len_utf8()
    }
    s[..end]
        .trim_end_matches(['.', ',', ';', ':', '!', '?', '\''])
        .len()
}
fn allowed(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, rest)| {
        !rest.is_empty()
            && ["http", "https", "mailto", "file"]
                .iter()
                .any(|x| x.eq_ignore_ascii_case(scheme))
    })
}
fn windows_path(b: &[u8]) -> bool {
    b.starts_with(b"\\\\") || matches!(b,[drive,b':',b'\\',..] if drive.is_ascii_alphabetic())
}
fn escaped(b: u8) -> bool {
    matches!(b, b'*' | b'_' | b'\x60' | b'~' | b'[' | b']' | b'#')
}

// Pair delimiters once. Unpaired ones retain their literal text.
struct Part<'a> {
    text: &'a str,
    flip: u8,
    code: bool,
    link: Option<&'a str>,
}
fn part(text: &str) -> Part<'_> {
    Part {
        text,
        flip: 0,
        code: false,
        link: None,
    }
}
fn inline(s: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    if b.first()
        .is_some_and(|&c| matches!(c, b'*' | b'[' | 96) && b.iter().all(|&v| v == c))
    {
        push(&mut out, s, Look::default(), None);
        return out;
    }
    let mut parts = Vec::new();
    let mut open: [Option<usize>; 5] = [None; 5];
    let (mut i, mut start) = (0, 0);
    let mut label = None;
    let mut no_close = false;
    while i < b.len() {
        let tail = &b[i..];
        if windows_path(tail) {
            i += tail
                .iter()
                .position(u8::is_ascii_whitespace)
                .unwrap_or(tail.len());
            continue;
        }
        if b[i] == b'\\' && b.get(i + 1).is_some_and(|&v| escaped(v)) {
            parts.push(part(&s[start..i]));
            start = i + 1;
            i += 2;
            continue;
        }
        if b[i] == b'\x60' {
            let n = tail.iter().take_while(|&&v| v == b'\x60').count();
            if let Some(end) = tail[n..].iter().position(|&v| v == b'\x60') {
                parts.push(part(&s[start..i]));
                let at = i + n + end;
                let close = b[at..].iter().take_while(|&&v| v == b'\x60').count();
                if n == close {
                    parts.push(Part {
                        code: true,
                        ..part(&s[i + n..at])
                    });
                } else {
                    parts.push(part(&s[i..at + close]))
                }
                i = at + close;
                start = i;
                continue;
            }
            i += n;
            continue;
        }
        if b[i] == b'[' {
            parts.push(part(&s[start..i]));
            label = Some(parts.len());
            parts.push(part("["));
            i += 1;
            start = i;
            continue;
        }
        if tail.starts_with(b"](") && !no_close {
            if let Some(index) = label.take() {
                let mut depth = 1;
                let end = tail[2..].iter().position(|c| {
                    match c {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => (),
                    }
                    depth == 0
                });
                if let Some(n) = end {
                    let url = &s[i + 2..i + 2 + n];
                    parts.push(part(&s[start..i]));
                    parts[index].text = "";
                    if allowed(url) {
                        for p in &mut parts[index + 1..] {
                            p.link = Some(url)
                        }
                    }
                    i += 3 + n;
                    start = i;
                    continue;
                }
                no_close = true;
            }
        }
        if tail.starts_with(b"http://") || tail.starts_with(b"https://") {
            let n = url_len(&s[i..]);
            parts.push(part(&s[start..i]));
            let url = &s[i..i + n];
            parts.push(Part {
                link: Some(url),
                ..part(url)
            });
            i += n;
            start = i;
            continue;
        }
        if matches!(b[i], b'*' | b'_' | b'~') {
            let n = tail.iter().take_while(|&&c| c == b[i]).count();
            let index = match (b[i], n) {
                (b'*', 1) => 0,
                (b'*', 2) => 1,
                (b'_', 1) => 2,
                (b'_', 2) => 3,
                (b'~', 2) => 4,
                _ => {
                    i += n;
                    continue;
                }
            };
            let prev = s[..i].chars().next_back();
            let next = s[i + n..].chars().next();
            let word = |c: char| c.is_alphanumeric() || c == '_';
            let close = prev.is_some_and(|c| !c.is_whitespace())
                && (b[i] != b'_' || !next.is_some_and(word));
            let begin = next.is_some_and(|c| !c.is_whitespace())
                && (b[i] != b'_' || !prev.is_some_and(word));
            parts.push(part(&s[start..i]));
            let mut marker = part(&s[i..i + n]);
            if let Some(at) = open[index].filter(|_| close) {
                open[index] = None;
                marker.flip = [1, 2, 1, 2, 4][index];
                parts[at].flip = marker.flip
            } else if begin {
                open[index] = Some(parts.len())
            }
            parts.push(marker);
            i += n;
            start = i;
            continue;
        }
        i += 1;
    }
    parts.push(part(&s[start..]));
    let mut style = 0;
    for p in parts {
        style ^= p.flip;
        if p.flip == 0 {
            let look = Look {
                bold: style & 2 != 0,
                italic: style & 1 != 0,
                strike: style & 4 != 0,
                code: p.code,
            };
            push(&mut out, p.text, look, p.link)
        }
    }
    out
}
pub fn parse(text: &str) -> Vec<Line> {
    source(text)
        .enumerate()
        .map(|(at, (_, s, code))| {
            if code {
                let mut spans = Vec::new();
                if !s.trim_start().starts_with(FENCE) {
                    push(&mut spans, s, Look::default(), None)
                }
                return Line {
                    at,
                    block: Block::Code,
                    depth: 0,
                    spans,
                };
            }
            let p = prefix(s);
            let depth = (p.indent.split('\t').map(|s| s.len() / 2).sum::<usize>()
                + p.indent.matches('\t').count())
            .min(5) as u8;
            Line {
                at,
                block: p.block,
                depth,
                spans: inline(p.body),
            }
        })
        .collect()
}
pub fn toggle(text: &str, line: usize) -> Option<String> {
    let (at, s, code) = source(text).nth(line)?;
    if code {
        return None;
    }
    let check = at + prefix(s).check?;
    let mut result = text.to_owned();
    result.replace_range(
        check..check + 1,
        if text.as_bytes()[check] == b' ' {
            "x"
        } else {
            " "
        },
    );
    Some(result)
}
pub fn todos(text: &str) -> (usize, usize) {
    let mut count = [0; 2];
    for (_, line, code) in source(text) {
        let p = prefix(line);
        if let (false, Block::Todo(done), false) = (code, p.block, p.body.trim().is_empty()) {
            count[done as usize] += 1
        }
    }
    (count[0], count[1])
}
/// The text without marks of a list at its end that nobody wrote anything after. Enter makes one
/// more than people need.
pub fn without_empty_end(mut text: &str) -> &str {
    while let Some((at, line, false)) = source(text).filter(|l| !l.1.trim().is_empty()).last() {
        let p = prefix(line);
        let mark = matches!(
            p.block,
            Block::Todo(_) | Block::Bullet | Block::Number(_) | Block::Quote
        );
        if !mark || !p.body.trim().is_empty() {
            break;
        }
        text = &text[..at];
    }
    text.trim_end()
}
fn plain(line: Line) -> String {
    line.spans.into_iter().map(|p| p.text).collect()
}
pub fn open_todos(text: &str) -> Vec<(usize, String)> {
    parse(text)
        .into_iter()
        .filter(|l| l.block == Block::Todo(false))
        .map(|l| (l.at, plain(l)))
        .filter(|l| !l.1.trim().is_empty())
        .collect()
}
pub fn first_words(text: &str, most: usize) -> String {
    if most == 0 {
        return String::new();
    }
    let Some(s) = parse(text)
        .into_iter()
        .map(plain)
        .find(|s| !s.trim().is_empty())
    else {
        return String::new();
    };
    let s = s.trim();
    if s.chars().count() <= most {
        return s.into();
    }
    let mut head: String = s.chars().take(most - 1).collect();
    if !s[head.len()..].starts_with(char::is_whitespace) {
        if let Some(i) = head.rfind(char::is_whitespace) {
            head.truncate(i)
        }
    }
    format!("{}…", head.trim_end())
}
/// The sign of a list that came by itself, when someone typed one of their own right after it.
pub fn twice(text: &str, caret: usize) -> Option<(usize, usize)> {
    let head = text.get(..caret)?;
    let at = head.rfind('\n').map_or(0, |i| i + 1);
    let line = &head[at..];
    let first = prefix(line);
    let second = prefix(first.body);
    let lists = |p: &Prefix| matches!(p.block, Block::Bullet | Block::Number(_) | Block::Todo(_));
    let own = lists(&first) && lists(&second) && second.body.is_empty() && second.indent.is_empty();
    // A box alone goes where the other box is.
    let dash = if first.body.starts_with('[') && line[first.indent.len()..].starts_with("- ") { 2 } else { 0 };
    let (from, to) = (at + first.indent.len() + dash, at + line.len() - first.body.len());
    (own && from < to).then_some((from, to))
}

pub fn enter(text: &str, caret: usize) -> Option<(usize, usize, String)> {
    if !text.is_char_boundary(caret) {
        return None;
    }
    let (at, line, code) = source(text).find(|(i, s, _)| caret >= *i && caret <= i + s.len())?;
    if code {
        return None;
    }
    let p = prefix(line);
    let marker = line.len() - p.body.len();
    if p.next.is_empty() || caret < at + marker {
        return None;
    }
    if p.body.trim().is_empty() {
        return Some((at + p.indent.len(), at + line.len(), String::new()));
    }
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    Some((caret, caret, format!("{newline}{}{}", p.indent, p.next)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocks() {
        let lines=parse("# A\n## B\n### C\n#### D\n  - bullet\n\t* b\n             + c\n3. a\n5) b\n> quote\n---\n***\n___\n\n\x60\x60\x60rust\n**x**\n- [ ] hidden\n\x60\x60\x60\n");
        use Block::*;
        assert_eq!(
            lines.iter().map(|l| l.block).collect::<Vec<_>>(),
            [
                Head(1),
                Head(2),
                Head(3),
                Text,
                Bullet,
                Bullet,
                Bullet,
                Number(3),
                Number(5),
                Quote,
                Rule,
                Rule,
                Rule,
                Blank,
                Code,
                Code,
                Code,
                Code
            ]
        );
        assert_eq!([lines[4].depth, lines[5].depth, lines[6].depth], [1, 1, 5]);
        assert!(lines[14].spans.is_empty() && lines[17].spans.is_empty());
        assert_eq!(lines[15].spans[0].text, "**x**");
        assert_eq!(lines[15].spans[0].look, Look::default());
    }
    #[test]
    fn formatting() {
        let s = inline("**bold** __bold__ *it* _it_ \x60*code*\x60 ~~gone~~");
        assert!(s[0].look.bold && s[2].look.bold && s[4].look.italic && s[6].look.italic);
        assert!(s[8].look.code && s[10].look.strike);
        assert_eq!(s[8].text, "*code*");
        let path = r"C:\folder\_file_\* \\server\share\a_b file_name_like_this **unclosed";
        assert_eq!(inline(path)[0].text, path);
        assert_eq!(
            inline(r"\*x\* \_ \~ \[ \] \# \a")[0].text,
            r"*x* _ ~ [ ] # \a"
        );
        let links=inline("[one](https://address) [two](file:///folder) [three](mailto:dest) [four](bad:one) http://host/a(b)).");
        assert_eq!(
            links
                .iter()
                .filter_map(|s| s.link.as_deref())
                .collect::<Vec<_>>(),
            [
                "https://address",
                "file:///folder",
                "mailto:dest",
                "http://host/a(b)"
            ]
        );
        assert!(links
            .iter()
            .any(|s| s.text.contains("four") && s.link.is_none()));
        assert_eq!(links.last().unwrap().text, ").");
    }
    #[test]
    fn tasks() {
        let s = "\r\n- [X] done\r\n  - [ ] **next**\r\n[ ] item\n[x] ok\n\x60\x60\x60\n- [ ] code";
        assert_eq!(todos(s), (2, 2));
        assert_eq!(
            open_todos(s),
            [(2, "next".to_string()), (3, "item".to_string())]
        );
        // A box without words is nothing to do.
        assert_eq!(todos("- [ ] a\n- [ ] \n- [x]\n- [ ] b"), (2, 0));
        assert_eq!(open_todos("- [ ] a\n- [ ]\n- [ ] b").len(), 2);
        assert_eq!(toggle(s, 1).unwrap(), s.replace("[X]", "[ ]"));
        assert_eq!(toggle(s, 2).unwrap(), s.replacen("[ ]", "[x]", 1));
        assert!(toggle(s, 6).is_none());
        assert_eq!(first_words("\n---\n# **Hello** world example", 9), "Hello…");
        assert_eq!(first_words("雪雪雪", 2), "雪…");
        assert_eq!(first_words("abc", 0), "");
    }
    #[test]
    fn empty_marks_at_the_end() {
        for (text, left) in [
            ("- [ ] a\n- [ ] b\n- [ ] ", "- [ ] a\n- [ ] b"),
            ("- a\n  - \n\n- ", "- a"),
            ("3. a\r\n4. ", "3. a"),
            ("- [ ] ", ""),
            ("It was in\n2026.", "It was in\n2026."),
            ("a\n-", "a\n-"),
            ("- [ ] a\n- [ ] \n- [ ] c  \n", "- [ ] a\n- [ ] \n- [ ] c"),
            ("\x60\x60\x60\n- ", "\x60\x60\x60\n-"),
            ("", ""),
        ] {
            assert_eq!(without_empty_end(text), left, "{text:?}");
        }
    }
    #[test]
    fn list_enter() {
        for (input, next) in [
            ("  - hi", "  - "),
            ("* hi", "* "),
            ("+ hi", "+ "),
            ("3. hi", "4. "),
            ("9) hi", "10) "),
            ("- [x] hi", "- [ ] "),
            ("> hi", "> "),
        ] {
            let i = input.len();
            assert_eq!(enter(input, i), Some((i, i, format!("\n{next}"))))
        }
        assert_eq!(enter("  - [ ] ", 8), Some((2, 8, String::new())));
        assert!(enter("text", 4).is_none());
        assert!(enter("- 雪", 3).is_none());
        assert_eq!(enter("a\r\n- b", 6).unwrap().2, "\r\n- ");
    }
    #[test]
    fn long_runs() {
        for c in ["*", "[", "\x60"] {
            let text = c.repeat(1 << 20);
            let now = std::time::Instant::now();
            assert_eq!(parse(&text).len(), 1);
            assert!(now.elapsed() < std::time::Duration::from_millis(200))
        }
    }
    #[test]
    fn one_sign_is_enough() {
        let cut = |s: &str| twice(s, s.len()).map(|(a, b)| format!("{}{}", &s[..a], &s[b..]));
        assert_eq!(cut("x\n  - [ ] - ").as_deref(), Some("x\n  - "));
        assert_eq!(cut("- * ").as_deref(), Some("* "));
        assert_eq!(cut("- [ ] [x] ").as_deref(), Some("- [x] "));
        assert_eq!(cut("2. 1. ").as_deref(), Some("1. "));
        for fine in ["- ", "- [ ] ", "- [x] ", "- a - ", "> - ", "- [ ] ", "a - ", "", "- \n- "] {
            assert_eq!(cut(fine), None, "{fine:?}");
        }
    }
    #[test]
    fn random() {
        let mut state = 127u32;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize
        };
        let alphabet: Vec<_> = "a雪_#*[]()!+-.>\\~\x60 \t\r\n".chars().collect();
        for _ in 0..20000 {
            let s: String = (0..next() % 48)
                .map(|_| alphabet[next() % alphabet.len()])
                .collect();
            let _ = parse(&s);
            let _ = toggle(&s, next() % 8);
            let _ = enter(&s, next() % (s.len() + 2));
            let _ = twice(&s, next() % (s.len() + 2));
            let _ = first_words(&s, next() % 32);
            let clean: String = s.chars().filter(|c| "a雪.!()".contains(*c)).collect();
            if !clean.is_empty() {
                assert_eq!(plain(parse(&clean).remove(0)), clean)
            }
        }
    }
}
