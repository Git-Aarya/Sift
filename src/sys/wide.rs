//! Conversions between Windows' UTF-16 and the byte form Rust's `OsStr` uses.
//!
//! Windows file names may hold text that isn't valid Unicode. `OsStr` keeps those intact, and so
//! does everything here, so an oddly named file can still be opened, renamed or deleted.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;

/// A null-terminated copy for passing to Windows.
pub struct Wide(Vec<u16>);

impl Wide {
    pub fn new(s: impl AsRef<OsStr>) -> Self {
        Self(s.as_ref().encode_wide().chain([0]).collect())
    }
    /// A path that works past 260 characters and is taken literally.
    pub fn path(p: &Path) -> Self {
        let mut v: Vec<u16> = p.as_os_str().encode_wide().map(|c| if c == b'/' as u16 { b'\\' as u16 } else { c }).collect();
        let starts = |v: &[u16], s: &str| v.len() >= s.len() && s.bytes().zip(v).all(|(a, &b)| a as u16 == b);
        if starts(&v, "\\\\?\\") || starts(&v, "\\\\.\\") {
            // Already literal.
        } else if starts(&v, "\\\\") {
            v.splice(0..2, "\\\\?\\UNC\\".encode_utf16());
        } else if v.len() >= 2 && v[1] == b':' as u16 {
            v.splice(0..0, "\\\\?\\".encode_utf16());
            if v.len() == 6 {
                v.push(b'\\' as u16);
            }
        }
        v.push(0);
        Self(v)
    }
    pub fn ptr(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }
    pub fn as_slice(&self) -> &[u16] {
        &self.0[..self.0.len() - 1]
    }
}

/// The same `\\?\` form as [`Wide::path`], as a `PathBuf` for `std::fs`.
pub fn literal(p: &Path) -> PathBuf {
    PathBuf::from(OsString::from_wide(Wide::path(p).as_slice()))
}

/// Appends a UTF-16 name to `out` in `OsStr`'s encoding.
pub fn push_name(out: &mut Vec<u8>, name: &[u16]) {
    if name.iter().all(|&c| c < 128) {
        out.extend(name.iter().map(|&c| c as u8));
    } else {
        out.extend_from_slice(OsString::from_wide(name).as_encoded_bytes());
    }
}

/// Text up to the first null, or all of it.
pub fn until_null(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())])
}

/// Bytes made by [`push_name`], as an `OsStr`.
pub fn os(bytes: &[u8]) -> &OsStr {
    // Every name in a listing came from `push_name` or a `&str`, and names are never cut.
    unsafe { OsStr::from_encoded_bytes_unchecked(bytes) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(p: &str) -> String {
        String::from_utf16(Wide::path(Path::new(p)).as_slice()).unwrap()
    }

    #[test]
    fn long_path_prefixes() {
        assert_eq!(text("C:\\a\\b"), "\\\\?\\C:\\a\\b");
        assert_eq!(text("C:"), "\\\\?\\C:\\");
        assert_eq!(text("C:/a/b"), "\\\\?\\C:\\a\\b");
        assert_eq!(text("\\\\srv\\share\\x"), "\\\\?\\UNC\\srv\\share\\x");
        assert_eq!(text("\\\\?\\C:\\a"), "\\\\?\\C:\\a");
    }

    #[test]
    fn names_that_are_not_unicode_survive() {
        let odd = [b'a' as u16, 0xd800, b'b' as u16];
        let mut v = Vec::new();
        push_name(&mut v, &odd);
        assert_eq!(os(&v).encode_wide().collect::<Vec<_>>(), odd);
    }
}
