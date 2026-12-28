//! Reads where a Windows shortcut leads. The shell can do this too, but it may spend many seconds
//! looking for a target on a drive or network that isn't there.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;

use super::wide::literal;

/// The file or folder a shortcut points to. `None` for damaged ones, and for those that lead to
/// something that isn't a file, such as a page of the Control Panel.
pub fn target(link: &Path) -> Option<PathBuf> {
    let b = std::fs::read(literal(link)).ok()?;
    parse(&b)
}

fn u16_at(b: &[u8], i: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(i..i.checked_add(2)?)?.try_into().ok()?) as usize)
}
fn u32_at(b: &[u8], i: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(i..i.checked_add(4)?)?.try_into().ok()?) as usize)
}

/// Text in the system's old code page, up to its null, kept in UTF-16.
fn ansi(b: &[u8], at: usize) -> Option<Vec<u16>> {
    let s = b.get(at..)?;
    let s = &s[..s.iter().position(|&c| c == 0)?];
    if s.is_ascii() {
        return Some(s.iter().map(|&c| c as u16).collect());
    }
    let mut w = vec![0u16; s.len()];
    let n = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), s, Some(&mut w)) };
    w.truncate(n.max(0) as usize);
    Some(w)
}
fn wide(b: &[u8], at: usize) -> Option<Vec<u16>> {
    Some(b.get(at..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect())
}

fn parse(b: &[u8]) -> Option<PathBuf> {
    if u32_at(b, 0)? != 0x4c {
        return None;
    }
    let flags = u32_at(b, 20)?;
    let mut at = 0x4c;
    if flags & 1 != 0 {
        at += 2 + u16_at(b, at)?;
    }
    if flags & 2 != 0 {
        let size = u32_at(b, at)?;
        if let Some(p) = b.get(at..at.checked_add(size)?).and_then(location).filter(|p| !p.is_empty()) {
            return Some(OsString::from_wide(&p).into());
        }
        at += size;
    }
    // Name, relative path, working folder, arguments and icon.
    for bit in 2..7 {
        if flags >> bit & 1 == 1 {
            at += 2 + u16_at(b, at)? * if flags & 0x80 != 0 { 2 } else { 1 };
        }
    }
    // Some only hold a path such as "%windir%\notepad.exe", in one of the blocks at the end.
    while let Some(size) = u32_at(b, at).filter(|s| *s >= 8) {
        if u32_at(b, at + 4)? == 0xa000_0001 {
            return wide(b.get(..at + size)?, at + 8 + 260).filter(|s| !s.is_empty()).map(|s| expand(&s));
        }
        at = at.checked_add(size)?;
    }
    None
}

/// The part that says which drive or share the target is on, and where on it.
fn location(i: &[u8]) -> Option<Vec<u16>> {
    let (head, flags) = (u32_at(i, 4)?, u32_at(i, 8)?);
    let modern = head >= 0x24;
    // Offsets of the wide versions come after the others, when there are any.
    let text = |old: usize, new: usize| match u32_at(i, new).filter(|&o| modern && o != 0) {
        Some(o) => wide(i, o),
        None => ansi(i, u32_at(i, old)?),
    };
    let rest = text(24, 32).unwrap_or_default();
    if flags & 1 != 0 {
        let mut p = text(16, 28)?;
        p.extend_from_slice(&rest);
        return Some(p);
    }
    if flags & 2 != 0 {
        let net = i.get(u32_at(i, 20)?..)?;
        let name = u32_at(net, 8)?;
        let mut share = if name > 0x14 { wide(net, u32_at(net, 20)?) } else { ansi(net, name) }?;
        if !rest.is_empty() {
            while share.last() == Some(&(b'\\' as u16)) {
                share.pop();
            }
            share.push(b'\\' as u16);
            share.extend_from_slice(&rest);
        }
        return Some(share);
    }
    None
}

fn expand(s: &[u16]) -> PathBuf {
    let mut wide_z = Vec::with_capacity(s.len() + 1);
    wide_z.extend_from_slice(s);
    wide_z.push(0);
    let mut out = [0u16; 1024];
    let n = unsafe { ExpandEnvironmentStringsW(PCWSTR(wide_z.as_ptr()), Some(&mut out)) };
    if n == 0 || n as usize > out.len() {
        return OsString::from_wide(s).into();
    }
    let len = out[..n as usize].iter().position(|&c| c == 0).unwrap_or(n as usize);
    OsString::from_wide(&out[..len]).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num(v: &mut Vec<u8>, n: u32) {
        v.extend_from_slice(&n.to_le_bytes());
    }
    fn head(flags: u32) -> Vec<u8> {
        let mut v = Vec::new();
        num(&mut v, 0x4c);
        v.extend([0; 16]);
        num(&mut v, flags);
        v.resize(0x4c, 0);
        v
    }

    #[test]
    fn local_and_network_targets() {
        // An item list to skip, then a local path with a suffix.
        let mut v = head(3);
        v.extend([3, 0, 9, 9, 9]);
        let mut i = Vec::new();
        for n in [0, 0x1c, 1, 0, 0x1c, 0, 0x1c + 6] {
            num(&mut i, n);
        }
        i.extend(b"C:\\ab\0\\c.txt\0");
        let n = i.len() as u32;
        i[..4].copy_from_slice(&n.to_le_bytes());
        v.extend(&i);
        assert_eq!(parse(&v), Some("C:\\ab\\c.txt".into()));

        let mut v = head(2);
        let mut i = Vec::new();
        for n in [0, 0x1c, 2, 0, 0, 0x1c, 0x1c + 0x14 + 12] {
            num(&mut i, n);
        }
        for n in [0, 0, 0x14, 0, 0] {
            num(&mut i, n);
        }
        i.extend(b"\\\\nas\\media\0films\\x\0");
        let n = i.len() as u32;
        i[..4].copy_from_slice(&n.to_le_bytes());
        v.extend(&i);
        assert_eq!(parse(&v), Some("\\\\nas\\media\\films\\x".into()));
    }

    #[test]
    fn a_path_with_variables() {
        let mut v = head(0x4 | 0x80);
        v.extend([2, 0, b'h', 0, b'i', 0]);
        num(&mut v, 0x314);
        num(&mut v, 0xa000_0001);
        v.extend([0; 260]);
        let at = v.len();
        v.extend("%SystemRoot%\\notepad.exe".encode_utf16().flat_map(u16::to_le_bytes));
        v.resize(at + 520, 0);
        num(&mut v, 0);
        let p = parse(&v).unwrap();
        assert!(p.is_file(), "{p:?}");
    }

    #[test]
    fn damaged_files_are_no_trouble() {
        let mut v = head(0xff);
        for n in 0..200u8 {
            v.push(n.wrapping_mul(37));
            let _ = parse(&v);
        }
        for cut in 0..v.len() {
            let _ = parse(&v[..cut]);
        }
        assert_eq!(parse(b"MZ"), None);
    }

    #[test]
    fn lone_surrogate_target_is_preserved() {
        use std::os::windows::ffi::OsStrExt;
        let mut v = head(2);
        let mut i = Vec::new();
        // Modern LinkInfo header (0x24): LocalBasePathOffsetUnicode at 0x24, empty suffix at its NUL.
        for n in [0, 0x24, 1, 0, 0, 0, 0, 0x24, 0x24 + 12] {
            num(&mut i, n);
        }
        let expected: [u16; 6] = [b'C' as u16, b':' as u16, b'\\' as u16, b'a' as u16, 0xd800, b'b' as u16];
        for c in expected.iter().chain(&[0u16]) {
            i.extend_from_slice(&c.to_le_bytes());
        }
        let n = i.len() as u32;
        i[..4].copy_from_slice(&n.to_le_bytes());
        v.extend(&i);
        let got = parse(&v).expect("surrogate target");
        assert_eq!(got.as_os_str().encode_wide().collect::<Vec<_>>(), expected);
    }
}
