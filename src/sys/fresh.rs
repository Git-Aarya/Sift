//! The kinds of new files that the programs on this PC offer, such as "Microsoft Access Database".
//! Windows keeps them with the file types, for the "New" menu.

use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows::Win32::System::Registry::{RegGetValueW, REG_BINARY, REG_ROUTINE_FLAGS, REG_VALUE_TYPE, RRF_RT_ANY};

use super::reg::{self, HKEY_CLASSES_ROOT};
use super::wide::Wide;

/// How a new file starts.
#[derive(Debug, Clone, PartialEq)]
enum Start {
    Empty,
    With(Vec<u8>),
    /// Like this file.
    Like(PathBuf),
}

/// A template is a small file. Anything else is a mistake of whoever registered it.
const MOST: u64 = 64 << 20;

/// The extensions, without a dot, that a program has something for. This looks at every file type
/// there is, which takes a moment.
pub fn types() -> Vec<String> {
    let mut all: Vec<String> = reg::subkeys(HKEY_CLASSES_ROOT, "")
        .into_iter()
        .filter_map(|k| k.strip_prefix('.').map(str::to_lowercase))
        .filter(|ext| !ext.is_empty() && start(ext).is_some())
        .collect();
    all.sort();
    all.dedup();
    all
}

/// What a new file of this type starts with. `None` when no program says anything about it.
pub fn body(ext: &str) -> Option<Vec<u8>> {
    match start(ext)? {
        Start::Empty => Some(Vec::new()),
        Start::With(b) => Some(b),
        Start::Like(p) => std::fs::read(p).ok(),
    }
}

fn start(ext: &str) -> Option<Start> {
    let own = format!(".{ext}");
    // The program that opens such files comes first.
    let program = reg::text(HKEY_CLASSES_ROOT, &own, "").filter(|p| !p.is_empty()).map(|p| format!("{own}\\{p}\\ShellNew"));
    [program, Some(format!("{own}\\ShellNew"))].into_iter().flatten().find_map(|key| at(&key))
}

/// What a `ShellNew` key says. Some want to run a program instead, which can't be done quietly.
fn at(key: &str) -> Option<Start> {
    if ["Handler", "Command"].iter().any(|n| bytes(key, n).is_some_and(|v| !v.is_empty())) {
        return None;
    }
    if let Some(name) = reg::text(HKEY_CLASSES_ROOT, key, "FileName").filter(|n| !n.is_empty()) {
        return template(&name).map(Start::Like);
    }
    if let Some(data) = bytes(key, "Data") {
        return Some(Start::With(data));
    }
    bytes(key, "NullFile").map(|_| Start::Empty)
}

/// Finds a template, which can be a mere name.
fn template(name: &str) -> Option<PathBuf> {
    let known = |var: &str, below: &str| std::env::var_os(var).map(|d| PathBuf::from(d).join(below).join(name));
    let own = PathBuf::from(name);
    let places = [
        Some(own.clone()).filter(|p| p.is_absolute()),
        known("SystemRoot", "ShellNew"),
        known("APPDATA", "Microsoft\\Windows\\Templates"),
        known("ProgramData", "Microsoft\\Windows\\Templates"),
    ];
    places.into_iter().flatten().find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() <= MOST))
}

/// A value of any type. Text loses the zero at its end.
fn bytes(key: &str, name: &str) -> Option<Vec<u8>> {
    let (k, n) = (Wide::new(key), Wide::new(name));
    let read = |kind: &mut REG_VALUE_TYPE, buf: Option<*mut u8>, len: &mut u32| unsafe {
        RegGetValueW(HKEY_CLASSES_ROOT, PCWSTR(k.ptr().0), PCWSTR(n.ptr().0), REG_ROUTINE_FLAGS(RRF_RT_ANY.0), Some(kind), buf.map(|b| b as *mut _), Some(len))
    };
    let (mut kind, mut len) = (REG_VALUE_TYPE::default(), 0u32);
    let r = read(&mut kind, None, &mut len);
    if r != ERROR_SUCCESS && r != ERROR_MORE_DATA || len > 1 << 20 {
        return None;
    }
    let mut buf = vec![0u8; len as usize + 2];
    len = buf.len() as u32;
    if read(&mut kind, Some(buf.as_mut_ptr()), &mut len) != ERROR_SUCCESS {
        return None;
    }
    buf.truncate(len as usize);
    if kind == REG_BINARY {
        return Some(buf);
    }
    // Written as text, it is meant to be plain text.
    let words: Vec<u16> = buf.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).take_while(|w| *w != 0).collect();
    Some(String::from_utf16_lossy(&words).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_this_pc_offers() {
        let start = std::time::Instant::now();
        let all = types();
        println!("note: {} types in {:?}: {all:?}", all.len(), start.elapsed());
        for ext in &all {
            assert!(!ext.starts_with('.') && *ext == ext.to_lowercase(), "{ext}");
            println!("note: {ext}: {:?} bytes", body(ext).map(|b| b.len()));
        }
        assert_eq!(body("there-is-no-such-type"), None);
        // Windows itself can make an empty archive.
        if let Some(zip) = body("zip") {
            assert!(zip.starts_with(b"PK\x05\x06") && zip.len() == 22);
        }
        assert_eq!(template("no such template.xyz"), None);
    }
}
