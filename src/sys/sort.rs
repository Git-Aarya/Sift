//! Ordering names the way people expect: "file 2" before "file 10", ignoring case and accents.

use std::cmp::Ordering;

/// The plain letter behind an accented one, in lower case.
fn base(c: char) -> char {
    let c = c.to_lowercase().next().unwrap_or(c);
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' => 'i',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ý' | 'ÿ' => 'y',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ź' | 'ż' | 'ž' => 'z',
        c => c,
    }
}

/// Decodes one character from `OsStr` bytes. Anything malformed counts as itself.
fn next_char(s: &[u8], at: usize) -> (char, usize) {
    let len = match s[at] {
        0..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    };
    let end = (at + len).min(s.len());
    match std::str::from_utf8(&s[at..end]).ok().and_then(|t| t.chars().next()) {
        Some(c) => (c, len),
        None => ('\u{fffd}', 1),
    }
}

/// Compares two names. Equal only when the bytes are equal, so the order never wobbles.
pub fn natural(a: &[u8], b: &[u8]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (x, y) = (a[i], b[j]);
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let run = |s: &[u8], mut at: usize| {
                while at < s.len() && s[at] == b'0' {
                    at += 1;
                }
                let from = at;
                while at < s.len() && s[at].is_ascii_digit() {
                    at += 1;
                }
                (from, at)
            };
            let ((f1, e1), (f2, e2)) = (run(a, i), run(b, j));
            // Without leading zeros, the longer number is the larger one.
            match (e1 - f1).cmp(&(e2 - f2)).then_with(|| a[f1..e1].cmp(&b[f2..e2])) {
                Ordering::Equal => (i, j) = (e1, e2),
                o => return o,
            }
        } else if x < 128 && y < 128 {
            match x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase()) {
                Ordering::Equal => (i, j) = (i + 1, j + 1),
                o => return o,
            }
        } else {
            let ((c, n), (d, m)) = (next_char(a, i), next_char(b, j));
            match base(c).cmp(&base(d)) {
                Ordering::Equal => (i, j) = (i + n, j + m),
                o => return o,
            }
        }
    }
    (a.len() - i).cmp(&(b.len() - j)).then_with(|| a.cmp(b))
}

/// The start of a name packed into a number. When two keys differ, [`natural`] agrees with them,
/// so most comparisons in a big sort never touch the names at all.
pub fn key(name: &[u8]) -> u64 {
    let mut k = [0u8; 8];
    let (mut at, mut n) = (0, 0);
    while n < 8 && at < name.len() {
        let c = name[at];
        if c.is_ascii_digit() {
            // The value of a number depends on its length, so stop at the first digit.
            k[n] = b'0';
            break;
        }
        if c < 128 {
            k[n] = c.to_ascii_lowercase();
            at += 1;
        } else {
            let (ch, len) = next_char(name, at);
            let b = base(ch);
            if !b.is_ascii() {
                k[n] = 0xff;
                break;
            }
            k[n] = b as u8;
            at += len;
        }
        n += 1;
    }
    u64::from_be_bytes(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(v: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = v.iter().map(|s| s.to_string()).collect();
        v.sort_by(|a, b| natural(a.as_bytes(), b.as_bytes()));
        v
    }

    #[test]
    fn numbers_sort_by_value() {
        assert_eq!(sorted(&["file10", "file9", "File1", "file 2", "file010b"]), ["file 2", "File1", "file9", "file10", "file010b"]);
        assert_eq!(sorted(&["v1.10", "v1.9", "v1.2.1", "v1.2"]), ["v1.2", "v1.2.1", "v1.9", "v1.10"]);
        // Far too long for any integer type.
        assert_eq!(natural(b"9999999999999999999999999", b"10000000000000000000000000"), Ordering::Less);
    }

    #[test]
    fn accents_sit_next_to_their_letter() {
        assert_eq!(sorted(&["zebra", "élan", "eagle", "Übung", "umbrella"]), ["eagle", "élan", "Übung", "umbrella", "zebra"]);
    }

    #[test]
    fn keys_never_disagree_with_the_full_comparison() {
        let mut seed = 7u32;
        let mut rnd = |n: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) % n
        };
        let parts = ["a", "B", "ab", "é", "日", "1", "02", "10", " ", "_", "-", ".", "z", "Ü", "0", "~"];
        let names: Vec<String> = (0..600).map(|_| (0..rnd(7)).map(|_| parts[rnd(parts.len() as u32) as usize]).collect()).collect();
        for a in &names {
            for b in &names {
                let (x, y) = (a.as_bytes(), b.as_bytes());
                assert_eq!(natural(x, y), natural(y, x).reverse(), "{a:?} {b:?}");
                match key(x).cmp(&key(y)) {
                    Ordering::Equal => {}
                    o => assert_eq!(o, natural(x, y), "{a:?} {b:?}"),
                }
            }
        }
    }

    #[test]
    fn broken_bytes_do_not_panic() {
        assert_ne!(natural(&[0xff, 0xc3], &[0xe2, 0x82]), Ordering::Equal);
        key(&[0xe2, 0x82]);
    }
}
