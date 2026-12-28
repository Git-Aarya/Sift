use super::*;

// Only read the one setting used for excludes. Includes, helpers and hooks are irrelevant here.
pub fn global() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    if let Ok(bytes) = load(&home.join(".gitconfig"), 1 << 20, &AtomicBool::new(false)) {
        let mut core = false;
        for line in String::from_utf8_lossy(&bytes).lines() {
            let s = line.trim();
            if s.starts_with('[') {
                core = s.eq_ignore_ascii_case("[core]");
                continue;
            }
            if !core {
                continue;
            }
            if let Some((name, value)) = s.split_once('=') {
                if name.trim().eq_ignore_ascii_case("excludesfile") {
                    let path = value.trim().trim_matches('"').replace("\\\\", "\\");
                    return local(&home, path.strip_prefix("~/").unwrap_or(&path));
                }
            }
        }
    }
    Some(home.join(".config/git/ignore"))
}
enum Token {
    Char(char),
    Any,
    Star,
    Recursive,
    Directories,
    Class(bool, Vec<(char, char)>),
}
pub struct Rule {
    base: usize,
    negative: bool,
    folder: bool,
    relative: bool,
    pattern: Vec<Token>,
}
impl Rule {
    fn parse(mut line: &str, base: usize) -> Option<Self> {
        if line.starts_with('#') || line.len() > 4096 {
            return None;
        }
        while line.ends_with(' ') {
            let tail = &line[..line.len() - 1];
            if tail.bytes().rev().take_while(|&c| c == b'\\').count() % 2 != 0 {
                break;
            }
            line = tail;
        }
        let negative = line.starts_with('!');
        if negative {
            line = &line[1..]
        }
        let folder = line.ends_with('/');
        if folder {
            line = &line[..line.len() - 1]
        }
        let relative = line.contains('/');
        let line = line.strip_prefix('/').unwrap_or(line);
        if line.is_empty() {
            return None;
        }
        let chars: Vec<_> = line.to_uppercase().chars().collect();
        let mut pattern = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            i += 1;
            pattern.push(match c {
                '\\' => {
                    i += 1;
                    Token::Char(*chars.get(i - 1)?)
                }
                '?' => Token::Any,
                '*' => {
                    let start = i - 1;
                    while chars.get(i) == Some(&'*') {
                        i += 1
                    }
                    if i - start >= 2 && (start == 0 || chars[start - 1] == '/') {
                        if chars.get(i) == Some(&'/') {
                            i += 1;
                            Token::Directories
                        } else if i == chars.len() {
                            Token::Recursive
                        } else {
                            Token::Star
                        }
                    } else {
                        Token::Star
                    }
                }
                '[' => {
                    let neg = matches!(chars.get(i), Some('!' | '^'));
                    if neg {
                        i += 1
                    }
                    let mut set = Vec::new();
                    while *chars.get(i)? != ']' || set.is_empty() {
                        if chars[i] == '\\' {
                            i += 1
                        }
                        let lo = *chars.get(i)?;
                        i += 1;
                        let hi = if chars.get(i) == Some(&'-') && chars.get(i + 1) != Some(&']') {
                            i += 1;
                            if chars.get(i) == Some(&'\\') {
                                i += 1
                            }
                            i += 1;
                            *chars.get(i - 1)?
                        } else {
                            lo
                        };
                        set.push((lo, hi));
                    }
                    i += 1;
                    Token::Class(neg, set)
                }
                _ => Token::Char(c),
            })
        }
        Some(Self {
            base,
            negative,
            folder,
            relative,
            pattern,
        })
    }
    // Work backwards over possible suffixes. A run of stars never needs backtracking.
    fn matches(&self, path: &[char], filename: usize, dir: bool) -> bool {
        if self.folder && !dir {
            return false;
        }
        let s = &path[if self.relative { self.base } else { filename }..];
        let n = s.len();
        if n.saturating_mul(self.pattern.len()) > 4_000_000 {
            return false;
        }
        let mut ok = vec![false; n + 1];
        ok[n] = true;
        for token in self.pattern.iter().rev() {
            match token {
                Token::Star | Token::Recursive | Token::Directories => {
                    let mut suffix = false;
                    for i in (0..n).rev() {
                        match token {
                            Token::Star => ok[i] |= s[i] != '/' && ok[i + 1],
                            Token::Recursive => ok[i] |= ok[i + 1],
                            _ => {
                                suffix |= s[i] == '/' && ok[i + 1];
                                ok[i] |= suffix
                            }
                        }
                    }
                }
                _ => {
                    for i in 0..n {
                        ok[i] = ok[i + 1]
                            && match token {
                                Token::Char(c) => *c == s[i],
                                Token::Any => s[i] != '/',
                                Token::Class(neg, set) => {
                                    s[i] != '/'
                                        && set.iter().any(|&(a, b)| s[i] >= a && s[i] <= b) != *neg
                                }
                                _ => false,
                            }
                    }
                    ok[n] = false
                }
            }
        }
        ok[0]
    }
}

#[derive(Default)]
pub struct Rules(Vec<Rule>);
impl Rules {
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn truncate(&mut self, n: usize) {
        self.0.truncate(n)
    }
    pub fn add(&mut self, path: &Path, base: &str, stop: &AtomicBool) {
        if let Ok(data) = load(path, 1 << 20, stop) {
            let offset = if base.is_empty() {
                0
            } else {
                base.chars().count() + 1
            };
            for line in String::from_utf8_lossy(&data)
                .trim_start_matches('\u{feff}')
                .lines()
            {
                if self.0.len() >= 32768 || stop.load(Relaxed) {
                    return;
                }
                if let Some(rule) = Rule::parse(line, offset) {
                    self.0.push(rule)
                }
            }
        }
    }
    pub fn ignored(&self, path: &str, dir: bool, stop: &AtomicBool) -> bool {
        let chars: Vec<_> = path.chars().collect();
        let filename = chars.iter().rposition(|&c| c == '/').map_or(0, |i| i + 1);
        for rule in self.0.iter().rev() {
            if stop.load(Relaxed) {
                return false;
            }
            if rule.matches(&chars, filename, dir) {
                return !rule.negative;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn patterns() {
        for (pattern, name, dir, expected) in [
            ("foo/", "a/foo", true, true),
            ("foo/", "a/foo", false, false),
            ("/foo", "a/foo", true, false),
            ("a/**/x", "a/x", false, true),
            ("a/**/x", "a/b/c/x", false, true),
            ("a/*/x", "a/b/c/x", false, false),
            ("**/[ab][!2-9]?.txt", "sub/A1c.txt", false, true),
            ("*.txt   ", "a.txt", false, true),
            ("foo\\ ", "foo ", false, true),
            ("\\#temp", "#temp", false, true),
            ("\\!foo", "!foo", false, true),
            ("a/**", "a/b/c", true, true),
            ("foo\\*", "fooZ", false, false),
        ] {
            let rules = Rules(vec![Rule::parse(pattern, 0).unwrap()]);
            assert_eq!(
                rules.ignored(&fold(name), dir, &AtomicBool::new(false)),
                expected,
                "{pattern}"
            )
        }
    }
}
