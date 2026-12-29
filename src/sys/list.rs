//! Reading folders, and the compact table every view in the app is built on.

use std::borrow::Cow;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Globalization::{CompareStringOrdinal, CSTR_EQUAL};
use windows::Win32::Storage::FileSystem::*;

use super::fmt::Ticks;
use super::kind::{self, Kind};
use super::wide::{os, push_name, Wide};

/// Size not known, as for a folder that hasn't been measured.
pub const UNKNOWN: u64 = u64::MAX;

pub const HIDDEN: u32 = 0x2;
pub const SYSTEM: u32 = 0x4;
pub const DIRECTORY: u32 = 0x10;
pub const REPARSE: u32 = 0x400;
/// The contents are in the cloud and would be downloaded on opening.
pub const CLOUD_ONLY: u32 = 0x0040_0000 | 0x0004_0000 | 0x1000;
/// "Always keep on this device".
pub const PINNED: u32 = 0x0008_0000;
/// "Free up space" was chosen for it.
pub const UNPINNED: u32 = 0x0010_0000;

/// One row. 48 bytes, so a folder with 100,000 files takes about 5 MB plus its names.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub size: u64,
    pub modified: Ticks,
    pub created: Ticks,
    pub attrs: u32,
    /// Which of [`Listing::dirs`] this is in.
    pub dir: u32,
    name_at: u32,
    name_len: u32,
    ext_len: u8,
    pub kind: Kind,
    /// A symbolic link or junction, as opposed to a cloud placeholder.
    pub link: bool,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.attrs & DIRECTORY != 0
    }
    pub fn is_hidden(&self) -> bool {
        self.attrs & HIDDEN != 0
    }
    pub fn known_size(&self) -> Option<u64> {
        (self.size != UNKNOWN).then_some(self.size)
    }
}

#[derive(Default, Clone)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// One folder for a normal listing. Several for search results, tags and the like.
    pub dirs: Vec<PathBuf>,
    names: Vec<u8>,
    /// For cloud and mail listings: one item per entry, in the same order.
    pub remote: Vec<connect::Item>,
}

/// What to fill in for a new row.
#[derive(Clone, Copy, Default)]
pub struct Meta {
    pub size: u64,
    pub modified: Ticks,
    pub created: Ticks,
    pub attrs: u32,
    pub dir: u32,
    pub link: bool,
}

/// Whether something is a copy, archive or download of ours that isn't finished yet. Those have such
/// a name for as long as that takes, and would otherwise jump in and out of a list.
fn in_the_making(name: &[u8]) -> bool {
    let Some(rest) = name.strip_prefix(b".") else { return false };
    let id = match rest.strip_suffix(b".part") {
        Some(r) => r.strip_prefix(b"sift-").unwrap_or(r),
        None => match [&b"op-"[..], b"archive-", b"converting-"].iter().find_map(|p| rest.strip_prefix(*p)) {
            Some(r) => r,
            None => return false,
        },
    };
    id.len() >= 16 && id.iter().all(u8::is_ascii_hexdigit)
}

impl Listing {
    pub fn of(dir: PathBuf) -> Self {
        Self { dirs: vec![dir], ..Default::default() }
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, name: &str, m: Meta) {
        let at = self.names.len();
        self.names.extend_from_slice(name.as_bytes());
        self.add(at, m);
    }
    pub fn push_wide(&mut self, name: &[u16], m: Meta) {
        let at = self.names.len();
        push_name(&mut self.names, name);
        self.add(at, m);
    }
    pub fn push_os(&mut self, name: &std::ffi::OsStr, m: Meta) {
        let at = self.names.len();
        self.names.extend_from_slice(name.as_encoded_bytes());
        self.add(at, m);
    }
    fn add(&mut self, at: usize, m: Meta) {
        let name = &self.names[at..];
        let attrs = if in_the_making(name) { m.attrs | HIDDEN } else { m.attrs };
        let dir = m.attrs & DIRECTORY != 0;
        let ext = if dir { &[][..] } else { extension(name) };
        let kind = if dir { Kind::Folder } else { kind::of(ext) };
        let (ext_len, name_len) = (ext.len() as u8, name.len() as u32);
        self.entries.push(Entry { size: if dir && m.size == 0 { UNKNOWN } else { m.size }, modified: m.modified, created: m.created, attrs, dir: m.dir, name_at: at as u32, name_len, ext_len, kind, link: m.link });
    }

    /// Gives a row another name, for showing it before the folder is read again.
    pub fn rename(&mut self, i: usize, name: &str) {
        let at = self.names.len();
        self.names.extend_from_slice(name.as_bytes());
        let dir = self.entries[i].is_dir();
        let ext = if dir { &[][..] } else { extension(name.as_bytes()) };
        let e = &mut self.entries[i];
        (e.name_at, e.name_len, e.ext_len) = (at as u32, name.len() as u32, ext.len() as u8);
        if !dir {
            e.kind = kind::of(ext);
        }
    }

    pub fn name_bytes(&self, i: usize) -> &[u8] {
        let e = &self.entries[i];
        &self.names[e.name_at as usize..][..e.name_len as usize]
    }
    pub fn name(&self, i: usize) -> Cow<'_, str> {
        String::from_utf8_lossy(self.name_bytes(i))
    }
    /// The extension without its dot. Empty for folders and names such as `.gitignore`.
    pub fn ext(&self, i: usize) -> &[u8] {
        let n = self.name_bytes(i);
        &n[n.len() - self.entries[i].ext_len as usize..]
    }
    pub fn path(&self, i: usize) -> PathBuf {
        match self.dirs.get(self.entries[i].dir as usize) {
            Some(d) => d.join(os(self.name_bytes(i))),
            None => PathBuf::from(os(self.name_bytes(i))),
        }
    }
    pub fn find(&self, name: &std::ffi::OsStr) -> Option<usize> {
        let n = name.as_encoded_bytes();
        (0..self.len()).find(|&i| self.name_bytes(i).eq_ignore_ascii_case(n))
    }
    pub fn shrink(&mut self) {
        self.entries.shrink_to_fit();
        self.names.shrink_to_fit();
    }
}

/// The part after the last dot, unless that dot starts the name or the rest is too long to be one.
pub fn extension(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|&c| c == b'.') {
        Some(0) | None => &[],
        Some(i) => {
            let e = &name[i + 1..];
            if e.len() > 16 || e.contains(&b' ') {
                &[]
            } else {
                e
            }
        }
    }
}

/// Why a folder couldn't be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    NotFound,
    Denied,
    /// A network place or a drive that isn't there right now.
    Offline,
    NotAFolder,
    Other(String),
}

impl Trouble {
    pub fn from_code(code: WIN32_ERROR) -> Self {
        match code {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_INVALID_NAME => Trouble::NotFound,
            ERROR_ACCESS_DENIED | ERROR_LOGON_FAILURE | ERROR_INVALID_PASSWORD | ERROR_ACCOUNT_RESTRICTION => Trouble::Denied,
            ERROR_BAD_NETPATH | ERROR_BAD_NET_NAME | ERROR_NETNAME_DELETED | ERROR_NOT_READY | ERROR_NETWORK_UNREACHABLE | ERROR_HOST_UNREACHABLE | ERROR_SEM_TIMEOUT | ERROR_UNEXP_NET_ERR | ERROR_REM_NOT_LIST | ERROR_CONNECTION_UNAVAIL | ERROR_NO_NETWORK | ERROR_NO_NET_OR_BAD_PATH => Trouble::Offline,
            ERROR_DIRECTORY => Trouble::NotAFolder,
            c => Trouble::Other(windows::core::Error::from(c).message()),
        }
    }
    pub fn text(&self) -> (&str, &str) {
        match self {
            Trouble::NotFound => ("This folder isn\u{2019}t here any more", "It may have been moved, renamed or deleted."),
            Trouble::Denied => ("You don\u{2019}t have access to this folder", "Windows only lets some accounts open it."),
            Trouble::Offline => ("This place isn\u{2019}t available", "Check the connection or plug the drive back in, then try again."),
            Trouble::NotAFolder => ("This isn\u{2019}t a folder", ""),
            Trouble::Other(m) => ("This folder couldn\u{2019}t be opened", m),
        }
    }
}

fn last() -> WIN32_ERROR {
    unsafe { GetLastError() }
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Reads a folder. Slow ones (network drives, mostly) report what they have so far through
/// `partial`, which returns false to stop early.
pub fn read(dir: &Path, partial: &mut dyn FnMut(&Listing) -> bool) -> Result<Listing, Trouble> {
    // A bare "C:" would read C:\ via Wide::path, so normalize it here too or joined paths stay relative.
    let dir: Cow<'_, Path> = {
        let w: Vec<u16> = dir.as_os_str().encode_wide().collect();
        if w.len() == 2 && w[1] == b':' as u16 {
            let mut rooted = w;
            rooted.push(b'\\' as u16);
            Cow::Owned(PathBuf::from(OsString::from_wide(&rooted)))
        } else {
            Cow::Borrowed(dir)
        }
    };
    let path = Wide::path(&dir);
    let mut out = Listing::of(dir.into_owned());
    let h = unsafe { CreateFileW(path.ptr(), FILE_LIST_DIRECTORY.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None) }.map_err(|_| Trouble::from_code(last()))?;
    let h = Handle(h);
    // u64s, because the records in it must be aligned to 8 bytes.
    let mut buf = vec![0u64; 8192];
    let bytes = (buf.len() * 8) as u32;
    let start = Instant::now();
    let mut next_report = Duration::from_millis(200);
    let mut class = FileFullDirectoryRestartInfo;
    loop {
        if unsafe { GetFileInformationByHandleEx(h.0, class, buf.as_mut_ptr() as *mut _, bytes) }.is_err() {
            match last() {
                ERROR_NO_MORE_FILES => break,
                // An empty drive root has no "." entry and says it found nothing.
                ERROR_FILE_NOT_FOUND if class == FileFullDirectoryRestartInfo => break,
                c if out.is_empty() => return Err(Trouble::from_code(c)),
                // Part of a listing is worth more than an error page.
                _ => break,
            }
        }
        class = FileFullDirectoryInfo;
        let mut at = 0usize;
        loop {
            // Windows filled the buffer with a chain of these, each at an aligned offset.
            let e = unsafe { &*((buf.as_ptr() as *const u8).add(at) as *const FILE_FULL_DIR_INFO) };
            let name = unsafe { std::slice::from_raw_parts(e.FileName.as_ptr(), e.FileNameLength as usize / 2) };
            if name != [46] && name != [46, 46] {
                out.push_wide(name, Meta { size: e.EndOfFile as u64, modified: e.LastWriteTime, created: e.CreationTime, attrs: e.FileAttributes, dir: 0, link: is_link(e.FileAttributes, e.EaSize) });
            }
            if e.NextEntryOffset == 0 {
                break;
            }
            at += e.NextEntryOffset as usize;
        }
        if start.elapsed() > next_report {
            next_report = start.elapsed() + Duration::from_millis(500);
            if !partial(&out) {
                break;
            }
        }
    }
    out.shrink();
    Ok(out)
}

/// For reparse points, Windows puts the tag where the size of extended attributes would go.
fn is_link(attrs: u32, tag: u32) -> bool {
    const SYMLINK: u32 = 0xA000_000C;
    const MOUNT_POINT: u32 = 0xA000_0003;
    attrs & REPARSE != 0 && matches!(tag, SYMLINK | MOUNT_POINT)
}

/// Details of a single path.
pub fn stat(path: &Path) -> Result<Meta, Trouble> {
    let mut d = WIN32_FILE_ATTRIBUTE_DATA::default();
    unsafe { GetFileAttributesExW(Wide::path(path).ptr(), GetFileExInfoStandard, &mut d as *mut _ as *mut _) }.map_err(|_| Trouble::from_code(last()))?;
    let t = |f: FILETIME| (f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64;
    Ok(Meta { size: (d.nFileSizeHigh as u64) << 32 | d.nFileSizeLow as u64, modified: t(d.ftLastWriteTime), created: t(d.ftCreationTime), attrs: d.dwFileAttributes, dir: 0, link: false })
}

/// A path with the capitals it really has. Unchanged when there is nothing there.
pub fn real_name(p: &Path) -> PathBuf {
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let mut buf = [0u16; 1024];
    let n = unsafe {
        let Ok(h) = CreateFileW(Wide::path(p).ptr(), 0, share, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, None) else { return p.into() };
        let h = Handle(h);
        GetFinalPathNameByHandleW(h.0, &mut buf, VOLUME_NAME_DOS) as usize
    };
    if n == 0 || n >= buf.len() {
        return p.into();
    }
    let raw = &buf[..n];
    let starts = |s: &[u16], lit: &str| s.len() >= lit.len() && lit.bytes().zip(s).all(|(a, &b)| a as u16 == b);
    let real: Vec<u16> = if starts(raw, "\\\\?\\UNC\\") {
        let mut v = Vec::with_capacity(raw.len() - 6);
        v.extend_from_slice(&[b'\\' as u16, b'\\' as u16]);
        v.extend_from_slice(&raw[8..]);
        v
    } else if starts(raw, "\\\\?\\") {
        raw[4..].to_vec()
    } else {
        raw.to_vec()
    };
    let asked: Vec<u16> = p.as_os_str().encode_wide().collect();
    // On the far side of a link or a mapped drive it goes by another name. Then the one that was
    // asked for is the better one. Comparing in UTF-16 preserves lone surrogates.
    if unsafe { CompareStringOrdinal(&real, &asked, true) } == CSTR_EQUAL {
        OsString::from_wide(&real).into()
    } else {
        p.into()
    }
}

/// Lists files given by full path, such as recent files or search results. Missing ones are left out.
pub fn from_paths<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Listing {
    let mut out = Listing::default();
    let mut seen: std::collections::HashMap<PathBuf, u32> = Default::default();
    for p in paths {
        let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { continue };
        let Ok(mut m) = stat(p) else { continue };
        m.dir = *seen.entry(dir.to_path_buf()).or_insert_with(|| {
            out.dirs.push(dir.to_path_buf());
            out.dirs.len() as u32 - 1
        });
        out.push_os(name, m);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_folder() {
        let dir = std::env::temp_dir().join(format!("list-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub folder")).unwrap();
        for i in 0..1500 {
            std::fs::write(dir.join(format!("file {i}.txt")), vec![b'x'; i % 7]).unwrap();
        }
        std::fs::write(dir.join("naïve 日本.PNG"), b"12345").unwrap();
        let low = PathBuf::from(dir.join("naïve 日本.png").to_string_lossy().to_lowercase());
        assert_eq!(real_name(&low).file_name(), Some("naïve 日本.PNG".as_ref()));
        assert_eq!(real_name(Path::new("C:\\not here")), PathBuf::from("C:\\not here"));
        let l = read(&dir, &mut |_| true).unwrap();
        assert_eq!(l.len(), 1502);
        let i = l.find("NAÏVE 日本.PNG".as_ref()).or_else(|| l.find("naïve 日本.PNG".as_ref())).unwrap();
        assert_eq!((l.entries[i].size, l.entries[i].kind, l.ext(i)), (5, Kind::Image, &b"PNG"[..]));
        assert_eq!(l.path(i), dir.join("naïve 日本.PNG"));
        let d = l.find("sub folder".as_ref()).unwrap();
        assert!(l.entries[d].is_dir() && l.entries[d].known_size().is_none());
        let mut l = l;
        l.rename(i, "other.txt");
        assert_eq!((&*l.name(i), l.entries[i].kind, l.ext(i)), ("other.txt", Kind::Text, &b"txt"[..]));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(read(&dir, &mut |_| true).err(), Some(Trouble::NotFound));
    }

    #[test]
    fn long_attachment_name() {
        let name = "a".repeat(65534) + "\u{754c}.txt";
        let mut l = Listing::default();
        l.push(&name, Meta::default());
        assert!(std::str::from_utf8(l.name_bytes(0)).is_ok());
        assert_eq!(l.ext(0), b"txt");
        l.rename(0, &(name + ".png"));
        assert_eq!(l.ext(0), b"png");
    }

    #[test]
    fn unfinished_files_are_hidden() {
        let id = "0123456789abcdef0123456789abcdef";
        for (name, hidden) in [
            (format!(".op-{id}"), true),
            (format!(".archive-{id}"), true),
            (format!(".converting-{}", &id[16..]), true),
            (format!(".{id}.part"), true),
            (format!(".sift-{id}.part"), true),
            (".op-art".into(), false),
            (".gitignore".into(), false),
            (format!("op-{id}"), false),
            (format!(".{id}"), false),
            ("film.part".into(), false),
            (".".into(), false),
        ] {
            let mut l = Listing::default();
            l.push(&name, Meta::default());
            assert_eq!(l.entries[0].is_hidden(), hidden, "{name}");
        }
    }

    #[test]
    fn extensions() {
        for (n, e) in [("a.txt", "txt"), (".gitignore", ""), ("a.tar.gz", "gz"), ("none", ""), ("Dr. No and friends", ""), ("x.", "")] {
            assert_eq!(extension(n.as_bytes()), e.as_bytes(), "{n}");
        }
    }

    #[test]
    fn bare_drive_produces_absolute_paths() {
        let l = read(Path::new("C:"), &mut |_| true).unwrap();
        assert_eq!(l.dirs, [PathBuf::from("C:\\")]);
        assert!(!l.is_empty());
        for i in 0..l.len() {
            let p = l.path(i);
            assert!(p.is_absolute() && p.starts_with("C:\\"), "{p:?}");
        }
    }

    #[test]
    fn real_name_keeps_lone_surrogates() {
        let dir = std::env::temp_dir().join(format!("list-surr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let odd_name = OsString::from_wide(&[b'A' as u16, 0xd800, b'b' as u16, b'.' as u16, b'T' as u16]);
        let odd_low = OsString::from_wide(&[b'a' as u16, 0xd800, b'b' as u16, b'.' as u16, b't' as u16]);
        let actual = dir.join(&odd_name);
        let asked = dir.join(&odd_low);
        std::fs::write(crate::sys::wide::literal(&actual), b"x").unwrap();
        let got = real_name(&asked);
        assert_eq!(got.file_name().unwrap().encode_wide().collect::<Vec<_>>(), odd_name.encode_wide().collect::<Vec<_>>());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
