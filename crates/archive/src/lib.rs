//! Opening, extracting and creating archives.
//!
//! Zip is handled here, in parallel, because it is what people use most. Every other format goes
//! through the `tar.exe` that ships with Windows, which reads 7z, RAR, ISO, CAB and tar in all
//! its compressed forms. Archives come from strangers, so nothing in one is trusted: not its
//! paths, not its sizes, not its links.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub type Result<T> = std::result::Result<T, Error>;

/// Shown to people, so the text is plain and complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Ask for a password, or say that the last one was wrong.
    Password {
        wrong: bool,
    },
    /// Not an archive, damaged, or a variant nothing here can read.
    Unreadable(String),
    /// An entry tried to land outside the destination, or something else that is never innocent.
    Unsafe(String),
    DiskFull,
    Cancelled,
    Io(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Password { wrong: true } => f.write_str("That password didn't work."),
            Error::Password { wrong: false } => f.write_str("This archive needs a password."),
            Error::DiskFull => f.write_str("There isn't enough free space."),
            Error::Cancelled => f.write_str("Cancelled."),
            Error::Unreadable(m) | Error::Unsafe(m) | Error::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

/// One file or folder inside an archive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// `folder/file.txt`: forward slashes, no slash at either end. Folders that are only implied
    /// by a file's path are listed too.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    /// Compressed size, when the format says.
    pub packed: Option<u64>,
    /// Unix seconds, or 0 when unknown.
    pub modified: i64,
    pub encrypted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarXz,
    TarZst,
}

impl Format {
    pub const ALL: [Format; 6] = [
        Format::Zip,
        Format::SevenZ,
        Format::Tar,
        Format::TarGz,
        Format::TarXz,
        Format::TarZst,
    ];
    pub fn ext(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::SevenZ => "7z",
            Format::Tar => "tar",
            Format::TarGz => "tar.gz",
            Format::TarXz => "tar.xz",
            Format::TarZst => "tar.zst",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Level {
    /// No compression, for things that are already compressed.
    Store,
    Fast,
    #[default]
    Normal,
    Smallest,
}

/// What to do when a file with that name is already there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Conflict {
    /// Adds " (2)" to the new one.
    #[default]
    KeepBoth,
    Skip,
    Replace,
}

/// Connects a running job to whoever started it. Called from several threads.
pub struct Control<'a> {
    pub cancel: &'a AtomicBool,
    /// (bytes done, bytes in total, name of a current file)
    pub progress: &'a (dyn Fn(u64, u64, &str) + Sync),
}

impl Control<'_> {
    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

mod crypto;
mod tar;
mod zip;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::fs::MetadataExt,
    sync::atomic::{AtomicU64, AtomicUsize},
    thread,
    time::{Duration, SystemTime},
};
use windows::{
    core::HSTRING,
    Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, MoveFileW},
};

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        match e.raw_os_error() {
            Some(112 | 39) => Self::DiskFull,
            _ if e.kind() == io::ErrorKind::UnexpectedEof => bad(),
            _ => Self::Io(e.to_string()),
        }
    }
}
fn bad() -> Error {
    Error::Unreadable("The archive is damaged or unsupported.".into())
}
fn unsafe_path() -> Error {
    Error::Unsafe("This archive contains an unsafe path or link.".into())
}
fn check_name(name: &str) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_uppercase();
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|v| v.is_control() || r#"<>:"/\|?*"#.contains(v))
        || matches!(
            stem.as_str(),
            "AUX" | "CON" | "NUL" | "PRN" | "CONIN$" | "CONOUT$"
        )
        || ["LPT", "COM"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|s| s.chars().count() == 1 && "123456789¹²³".contains(s))
        })
    {
        return Err(unsafe_path());
    }
    Ok(())
}
fn clean(name: &str) -> Result<String> {
    let name = name.replace('\\', "/");
    if name.starts_with('/') || name.len() > 32767 {
        return Err(unsafe_path());
    }
    let mut parts = vec![];
    for part in name.split('/').filter(|v| !matches!(*v, "" | ".")) {
        check_name(part)?;
        parts.push(part);
        if parts.len() > 256 {
            return Err(unsafe_path());
        }
    }
    if parts.is_empty() {
        return Err(unsafe_path());
    }
    Ok(parts.join("/"))
}
fn link(m: &fs::Metadata) -> bool {
    m.file_attributes() & 0x400 != 0
}
fn directory(p: &Path, create: bool) -> Result<()> {
    if p.as_os_str().is_empty() {
        return Ok(());
    }
    let mut current = PathBuf::new();
    for component in p.components() {
        current.push(component);
        if matches!(component, std::path::Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(m) if link(&m) || !m.is_dir() => return Err(unsafe_path()),
            Ok(_) => {}
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => fs::create_dir(&current)?,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn parent(p: &Path) -> &Path {
    p.parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
fn wide(p: &Path) -> HSTRING {
    HSTRING::from(p.as_os_str())
}
fn move_new(from: &Path, to: &Path) -> Result<()> {
    unsafe { MoveFileW(&wide(from), &wide(to)) }
        .map_err(|_| Error::Io("The destination exists or cannot be written.".into()))
}
fn space(dir: &Path, n: u64) -> Result<()> {
    let mut available = 0;
    unsafe { GetDiskFreeSpaceExW(&wide(dir), Some(&mut available), None, None) }
        .map_err(|_| Error::Io("Could not check free disk space.".into()))?;
    if n > available {
        Err(Error::DiskFull)
    } else {
        Ok(())
    }
}
fn time(m: &fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}
fn restore(p: &Path, t: i64) -> Result<()> {
    if t > 0 {
        use std::os::windows::fs::OpenOptionsExt;
        let f = File::options()
            .access_mode(0x100)
            .custom_flags(0x02000000 | 0x00200000)
            .open(p)?;
        f.set_modified(
            SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_secs(t as u64))
                .ok_or_else(bad)?,
        )?;
    }
    Ok(())
}
fn zone(p: &Path) -> PathBuf {
    let mut name = p.as_os_str().to_owned();
    name.push(":Zone.Identifier");
    name.into()
}
fn mark(archive: &Path) -> Result<Option<Vec<u8>>> {
    let mut b = vec![];
    match File::open(zone(archive)) {
        Ok(f) => {
            f.take(65537).read_to_end(&mut b)?;
            if b.len() > 65536 {
                return Err(bad());
            }
            Ok(Some(b))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
struct Stage(PathBuf);
impl Stage {
    fn new(dir: &Path) -> Result<Self> {
        directory(dir, false)?;
        let mut b = [0; 16];
        use windows::Win32::Security::Cryptography::*;
        unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok() }
            .map_err(|_| bad())?;
        let p = dir.join(format!(".archive-{:032x}", u128::from_le_bytes(b)));
        fs::create_dir(&p)?;
        Ok(Self(p))
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn unique(p: &Path, folder: bool) -> PathBuf {
    let mut target = p.to_owned();
    let (stem, ext) = if folder {
        (p.file_name(), String::new())
    } else {
        (
            p.file_stem(),
            p.extension()
                .map(|s| format!(".{}", s.to_string_lossy()))
                .unwrap_or_default(),
        )
    };
    let mut n = 2;
    while fs::symlink_metadata(&target).is_ok() {
        target = p.with_file_name(format!(
            "{} ({n}){ext}",
            stem.unwrap_or_default().to_string_lossy()
        ));
        n += 1
    }
    target
}
fn workers() -> usize {
    thread::available_parallelism()
        .map_or(2, usize::from)
        .min(8)
}
struct Meter<'a> {
    done: AtomicU64,
    total: u64,
    ctl: &'a Control<'a>,
}
impl Meter<'_> {
    fn step(&self, n: u64, name: &str) -> Result<()> {
        self.ctl.check()?;
        let done = self.done.fetch_add(n, Ordering::Relaxed) + n;
        (self.ctl.progress)(done, self.total, name);
        self.ctl.check()
    }
}
pub fn is_archive(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        matches!(
            e.to_string_lossy().to_ascii_lowercase().as_str(),
            "zip"
                | "7z"
                | "rar"
                | "tar"
                | "tgz"
                | "tbz"
                | "tbz2"
                | "txz"
                | "tzst"
                | "gz"
                | "xz"
                | "zst"
                | "bz2"
                | "cab"
                | "iso"
                | "jar"
                | "war"
                | "apk"
                | "epub"
                | "xpi"
                | "cpio"
                | "ar"
                | "deb"
                | "lha"
                | "lzh"
                | "zipx"
        )
    })
}
struct Catalog {
    entries: Vec<Entry>,
    native: Option<Vec<zip::Record>>,
}
fn catalog(path: &Path, ctl: &Control) -> Result<Catalog> {
    ctl.check()?;
    let mut f = File::open(path)?;
    let mut sig = [0; 4];
    let n = f.read(&mut sig)?;
    if n < 4 {
        return Err(bad());
    }
    let is_zip = &sig[..2] == b"PK"
        || path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    if is_zip {
        let records = zip::read(f, ctl)?;
        let entries = records.iter().map(|v| v.entry.clone()).collect();
        let native = records
            .iter()
            .all(zip::Record::supported)
            .then_some(records);
        Ok(Catalog { entries, native })
    } else {
        Ok(Catalog {
            entries: tar::list(path, ctl)?,
            native: None,
        })
    }
}
fn implied(entries: Vec<Entry>) -> Result<Vec<Entry>> {
    let mut dirs = HashSet::new();
    let mut out = vec![];
    let mut budget = 64usize << 20;
    let explicit: HashMap<_, _> = entries
        .iter()
        .filter(|v| v.is_dir)
        .map(|e| (e.path.clone(), e.clone()))
        .collect();
    for e in entries {
        for (i, _) in e.path.match_indices('/') {
            let dir = &e.path[..i];
            if dirs.insert(dir.to_owned()) {
                budget = budget.checked_sub(dir.len() + 96).ok_or_else(bad)?;
                out.push(explicit.get(dir).cloned().unwrap_or_else(|| Entry {
                    path: dir.to_owned(),
                    is_dir: true,
                    ..Entry::default()
                }))
            }
        }
        if !e.is_dir || dirs.insert(e.path.clone()) {
            out.push(e)
        }
    }
    Ok(out)
}
pub fn list(archive: &Path, _password: Option<&str>, ctl: &Control) -> Result<Vec<Entry>> {
    implied(catalog(archive, ctl)?.entries)
}
/// Where an entry goes below the destination, or `None` when it wasn't asked for. Something that
/// was picked inside a folder of the archive goes there directly, without the folders above it.
fn chosen<'a>(path: &'a str, only: &[String]) -> Option<&'a str> {
    if only.is_empty() {
        return Some(path);
    }
    let of = |v: &&String| {
        path.strip_prefix(v.as_str())
            .is_some_and(|s| s.is_empty() || s.starts_with('/'))
    };
    let v = only.iter().find(of)?;
    Some(&path[v.rfind('/').map_or(0, |i| i + 1)..])
}
fn unpack(
    path: &Path,
    cat: &Catalog,
    indices: &[usize],
    stage: &Stage,
    password: Option<&str>,
    meter: &Meter,
) -> Result<()> {
    if let Some(records) = &cat.native {
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        thread::scope(|scope| {
            let mut jobs = vec![];
            for _ in 0..workers().min(indices.len()) {
                jobs.push(scope.spawn(|| -> Result<()> {
                    let mut archive = File::open(path)?;
                    while !stop.load(Ordering::Relaxed) {
                        meter.ctl.check()?;
                        let Some(&i) = indices.get(next.fetch_add(1, Ordering::Relaxed)) else {
                            break;
                        };
                        let mut out = File::create_new(stage.0.join(i.to_string()))?;
                        if let Err(e) =
                            zip::extract(&mut archive, &records[i], password, &mut out, meter)
                        {
                            stop.store(true, Ordering::Relaxed);
                            return Err(e);
                        }
                    }
                    Ok(())
                }))
            }
            for j in jobs {
                j.join().map_err(|_| bad())??
            }
            Ok(())
        })
    } else {
        for &i in indices {
            let e = &cat.entries[i];
            if e.encrypted {
                return Err(tar::encrypted());
            }
            tar::extract(path, e, &stage.0.join(i.to_string()), meter)?
        }
        Ok(())
    }
}
pub fn extract(
    archive: &Path,
    only: &[String],
    dest: &Path,
    conflict: Conflict,
    password: Option<&str>,
    ctl: &Control,
) -> Result<Vec<PathBuf>> {
    let cat = catalog(archive, ctl)?;
    let mut indices = vec![];
    let mut total = 0u64;
    for (i, e) in cat.entries.iter().enumerate() {
        if chosen(&e.path, only).is_some() && !e.is_dir {
            indices.push(i);
            total = total.checked_add(e.size).ok_or(Error::DiskFull)?
        }
    }
    let ancestor = dest
        .ancestors()
        .find(|p| p.is_dir())
        .unwrap_or(Path::new("."));
    directory(ancestor, false)?;
    space(ancestor, total)?;
    let stage = Stage::new(ancestor)?;
    let motw = mark(archive)?;
    let meter = Meter {
        ctl,
        done: AtomicU64::new(0),
        total,
    };
    unpack(archive, &cat, &indices, &stage, password, &meter)?;
    for &i in &indices {
        ctl.check()?;
        let file = stage.0.join(i.to_string());
        let m = fs::symlink_metadata(&file)?;
        if !m.is_file() || link(&m) || m.len() != cat.entries[i].size {
            return Err(bad());
        }
        if let Some(b) = &motw {
            fs::write(zone(&file), b)?
        }
        restore(&file, cat.entries[i].modified)?;
    }
    ctl.check()?;
    // No output is exposed until every selected file has been verified.
    let mut tops = vec![];
    let mut directories = vec![];
    for (i, e) in cat.entries.iter().enumerate() {
        let Some(below) = chosen(&e.path, only) else {
            continue;
        };
        let mut target = dest.join(below);
        if e.is_dir {
            let existed = target.exists();
            directory(&target, true)?;
            if existed {
                continue;
            }
            directories.push((target.clone(), e.modified));
        } else {
            directory(parent(&target), true)?;
            if let Ok(m) = fs::symlink_metadata(&target) {
                if link(&m) {
                    return Err(unsafe_path());
                }
                match conflict {
                    Conflict::Skip => continue,
                    Conflict::KeepBoth => target = unique(&target, false),
                    Conflict::Replace if m.is_dir() => return Err(unsafe_path()),
                    _ => {}
                }
            }
            let file = stage.0.join(i.to_string());
            if conflict == Conflict::Replace {
                fs::rename(file, &target)?
            } else {
                move_new(&file, &target)?
            }
        }
        if let Ok(rel) = target.strip_prefix(dest) {
            if let Some(first) = rel.components().next() {
                let p = dest.join(first);
                if !tops.contains(&p) {
                    tops.push(p)
                }
            }
        }
    }
    for (p, t) in directories.into_iter().rev() {
        restore(&p, t)?
    }
    Ok(tops)
}
pub fn extract_here(archive: &Path, password: Option<&str>, ctl: &Control) -> Result<PathBuf> {
    let entries = list(archive, password, ctl)?;
    let root = entries
        .first()
        .filter(|v| {
            v.is_dir
                && entries
                    .iter()
                    .all(|e| e.path.split('/').next() == Some(&v.path))
        })
        .map(|v| v.path.as_str());
    let stem = archive
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or("Archive");
    let stem = stem.strip_suffix(".tar").unwrap_or(stem);
    let name = root.unwrap_or(stem);
    check_name(name)?;
    let dir = parent(archive);
    let target = unique(&dir.join(name), true);
    let stage = Stage::new(dir)?;
    let inner = stage.0.join("out");
    fs::create_dir(&inner)?;
    extract(archive, &[], &inner, Conflict::KeepBoth, password, ctl)?;
    let source = if let Some(name) = root {
        inner.join(name)
    } else {
        inner
    };
    ctl.check()?;
    move_new(&source, &target)?;
    Ok(target)
}
struct Source {
    path: PathBuf,
    entry: Entry,
}
fn sources(paths: &[PathBuf], folder: &str, ctl: &Control) -> Result<Vec<Source>> {
    let mut items = vec![];
    let mut pending = vec![];
    for path in paths.iter().rev() {
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(unsafe_path)?;
        pending.push((
            path.clone(),
            if folder.is_empty() {
                name.to_owned()
            } else {
                format!("{folder}/{name}")
            },
        ))
    }
    while let Some((path, name)) = pending.pop() {
        ctl.check()?;
        let path_name = clean(&name)?;
        let m = fs::symlink_metadata(&path)?;
        if link(&m) {
            return Err(unsafe_path());
        }
        if m.is_dir() {
            for child in fs::read_dir(&path)? {
                let child = child?;
                let leaf = child.file_name().into_string().map_err(|_| unsafe_path())?;
                pending.push((child.path(), format!("{path_name}/{leaf}")))
            }
        }
        items.push(Source {
            path,
            entry: Entry {
                path: path_name,
                is_dir: m.is_dir(),
                size: if m.is_dir() { 0 } else { m.len() },
                modified: time(&m),
                ..Entry::default()
            },
        })
    }
    Ok(items)
}
pub fn create(
    dest: &Path,
    paths: &[PathBuf],
    format: Format,
    level: Level,
    password: Option<&str>,
    ctl: &Control,
) -> Result<()> {
    ctl.check()?;
    if fs::symlink_metadata(dest).is_ok() {
        return Err(Error::Io("The archive already exists.".into()));
    }
    if format != Format::Zip {
        let destination = fs::canonicalize(parent(dest))?;
        for src in paths {
            if src.is_dir() && destination.starts_with(fs::canonicalize(src)?) {
                return Err(Error::Io(
                    "Choose a destination outside the source folder.".into(),
                ));
            }
        }
    }
    let input = sources(paths, "", ctl)?;
    let dir = parent(dest);
    let stage = Stage::new(dir)?;
    let tmp = stage.0.join(format!("new.{}", format.ext()));
    if format == Format::Zip {
        zip::write(&tmp, input, level, password, None, ctl)?
    } else {
        if password.is_some() {
            return Err(tar::encrypted());
        }
        tar::create(&tmp, paths, format, ctl)?
    }
    ctl.check()?;
    move_new(&tmp, dest)
}
pub fn add_to_zip(
    archive: &Path,
    folder: &str,
    paths: &[PathBuf],
    conflict: Conflict,
    ctl: &Control,
) -> Result<()> {
    ctl.check()?;
    let input = sources(paths, folder, ctl)?;
    let stage = Stage::new(parent(archive))?;
    let tmp = stage.0.join("new.zip");
    zip::write(
        &tmp,
        input,
        Level::Normal,
        None,
        Some((archive, conflict)),
        ctl,
    )?;
    if let Some(b) = mark(archive)? {
        fs::write(zone(&tmp), b)?
    }
    ctl.check()?;
    fs::rename(tmp, archive)?;
    Ok(())
}
#[cfg(test)]
mod tests;
