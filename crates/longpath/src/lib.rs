//! Paths past 260 characters, whatever Windows is set to.
//!
//! Rust's own file functions see to them by themselves. Windows' functions want them in a certain
//! form, and some programs behind those don't like that form for any other path.

use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, Prefix};

use windows::core::{Result, HSTRING};
use windows::Win32::Storage::FileSystem::MoveFileW;

/// From here on Windows can refuse a path. Folders need a bit of room for what goes into them.
const LONG: usize = 248;

/// If it is long, `C:\a` becomes `\\?\C:\a`, and `\\nas\a` becomes `\\?\UNC\nas\a`.
pub fn long(p: &Path) -> HSTRING {
    let Ok(p) = std::path::absolute(p) else {
        return HSTRING::from(p.as_os_str());
    };
    if p.as_os_str().encode_wide().count() < LONG {
        return HSTRING::from(p.as_os_str());
    }
    let (start, skip) = match p.components().next() {
        Some(Component::Prefix(x)) => match x.kind() {
            Prefix::Disk(_) => (r"\\?\", 0),
            Prefix::UNC(..) => (r"\\?\UNC\", 2),
            _ => ("", 0),
        },
        _ => ("", 0),
    };
    let text = p.as_os_str().encode_wide().skip(skip);
    HSTRING::from_wide(&start.encode_utf16().chain(text).collect::<Vec<_>>())
}

/// Gives something another name or place, unless something else is there already. Rust's own
/// function would replace that.
pub fn move_new(from: &Path, to: &Path) -> Result<()> {
    unsafe { MoveFileW(&long(from), &long(to)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn every_kind_of_path() {
        let f = |s: &str| long(Path::new(s)).to_string();
        assert_eq!(f(r"C:\a\b"), r"C:\a\b");
        let much = "x".repeat(250);
        let f = |s: &str| f(&format!("{s}{much}")).replace(&much, "");
        assert_eq!(f(r"C:\a\b"), r"\\?\C:\a\b");
        assert_eq!(f("C:/a/../b"), r"\\?\C:\b");
        assert_eq!(f(r"\\nas\share\x"), r"\\?\UNC\nas\share\x");
        assert_eq!(f(r"\\?\C:\a"), r"\\?\C:\a");
        assert!(f("a").starts_with(r"\\?\") && f("a").ends_with(r"\a"));
    }

    #[test]
    fn nothing_is_replaced_far_down() {
        let top = std::env::temp_dir().join(format!("longpath-{}", std::process::id()));
        let dir = (0..12).fold(top.clone(), |d, _| d.join("a folder with a long name"));
        fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::write(&a, "new").unwrap();
        move_new(&a, &b).unwrap();
        fs::write(&a, "mine").unwrap();
        assert!(move_new(&b, &a).is_err());
        assert_eq!(
            (fs::read(&a).unwrap(), fs::read(&b).unwrap()),
            (b"mine".to_vec(), b"new".to_vec())
        );
        fs::remove_dir_all(top).unwrap();
    }
}
