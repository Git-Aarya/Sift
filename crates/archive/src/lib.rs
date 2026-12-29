//! Opening, extracting and creating archives.
//!
//! ZIP is handled here, in parallel, because it is what people use most. Every other format goes
//! through the library that ships with Windows, which reads 7z, RAR, ISO, CAB and TAR in all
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
            Error::Password { wrong: true } => f.write_str("That password didn\u{2019}t work."),
            Error::Password { wrong: false } => f.write_str("This archive needs a password."),
            Error::DiskFull => f.write_str("There isn\u{2019}t enough free space."),
            Error::Cancelled => f.write_str("Cancelled."),
            Error::Unreadable(m) | Error::Unsafe(m) | Error::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

/// One file or folder inside an archive.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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

mod blocks;
mod crypto;
mod inflate64;
mod seven;
mod system;
mod zip;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    sync::atomic::{AtomicU64, AtomicUsize},
    thread,
    time::{Duration, SystemTime},
};
use longpath::long;
use windows::{
    core::HSTRING,
    Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
    Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, ReplaceFileW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, REPLACEFILE_IGNORE_MERGE_ERRORS},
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
/// A name that Windows can have, as close to this one as possible.
fn safe_name(name: &str) -> String {
    let mut s: String = name.chars().map(|c| if c.is_control() || r#"<>:"|?*"#.contains(c) { '_' } else { c }).collect();
    if s.ends_with(['.', ' ']) {
        s.pop();
        s.push('_')
    }
    let stem = s.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    if matches!(stem.as_str(), "AUX" | "CON" | "NUL" | "PRN" | "CONIN$" | "CONOUT$")
        || ["LPT", "COM"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|s| s.chars().count() == 1 && "123456789¹²³".contains(s))
        })
    {
        s.insert(0, '_')
    }
    if s.encode_utf16().count() > 255 {
        let ext = s.rfind('.').map(|i| s[i..].to_owned()).filter(|e| e.len() < 20).unwrap_or_default();
        let keep: String = s.chars().take(120).collect();
        s = keep + &ext
    }
    s
}
/// Turns a path in an archive into one below the folder it is unpacked to, which is empty for that
/// folder itself. A path that wants to go up is never innocent.
fn clean(name: &str) -> Result<String> {
    if name.len() > 32767 {
        return Err(unsafe_path());
    }
    let name = name.replace('\\', "/");
    let mut parts: Vec<String> = vec![];
    for part in name.split('/').filter(|v| !matches!(*v, "" | ".")) {
        if part == ".." || parts.len() == 256 {
            return Err(unsafe_path());
        }
        // The letter of a drive that was in there by mistake.
        if parts.is_empty() && part.len() == 2 && part.ends_with(':') {
            continue;
        }
        parts.push(safe_name(part))
    }
    Ok(parts.join("/"))
}
/// Stands for a name, however it is written. Windows makes no difference between large and small.
fn key(name: &str) -> String {
    let large = |c: char| {
        let mut l = c.to_uppercase();
        l.next().filter(|_| l.next().is_none()).unwrap_or(c)
    };
    name.chars().map(large).collect()
}
/// The same path with the first number after it that makes it free: "folder/name (2).txt".
fn numbered(path: &str, taken: impl Fn(&str) -> bool) -> String {
    let at = path.rfind('/').map_or(0, |i| i + 1);
    let dot = path[at..].rfind('.').filter(|i| *i > 0).map_or(path.len(), |i| at + i);
    let (stem, ext) = path.split_at(dot);
    (2u64..).map(|n| format!("{stem} ({n}){ext}")).find(|p| !taken(p)).unwrap_or_default()
}
/// Says which file it was that couldn't be read.
fn reading(p: &Path, e: io::Error) -> Error {
    let name = p.file_name().unwrap_or(p.as_os_str()).to_string_lossy();
    Error::Io(match e.raw_os_error() {
        Some(32 | 33) => format!("Another program is using \u{201c}{name}\u{201d}."),
        Some(5) => format!("You don\u{2019}t have permission to read \u{201c}{name}\u{201d}."),
        _ => format!("\u{201c}{name}\u{201d} couldn\u{2019}t be read: {e}"),
    })
}
fn changed(p: &Path) -> Error {
    let name = p.file_name().unwrap_or(p.as_os_str()).to_string_lossy();
    Error::Io(format!("\u{201c}{name}\u{201d} changed while it was being read."))
}
fn parent(p: &Path) -> &Path {
    p.parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
fn move_new(from: &Path, to: &Path) -> Result<()> {
    longpath::move_new(from, to)
        .map_err(|_| Error::Io("The destination exists or cannot be written.".into()))
}
/// How much can still be written there. Some drives don't say.
fn space(dir: &Path) -> u64 {
    let mut free = 0;
    match unsafe { GetDiskFreeSpaceExW(&long(dir), Some(&mut free), None, None) } {
        Ok(()) => free,
        Err(_) => u64::MAX,
    }
}
fn time(m: &fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}
/// Gives an open file its time.
fn stamp(f: &File, t: i64) -> io::Result<()> {
    match SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(t.max(0) as u64)) {
        Some(at) if t > 0 => f.set_modified(at),
        _ => Ok(()),
    }
}
/// The same for a folder. That it can't be done is no reason to stop.
fn stamp_folder(p: &Path, t: i64) {
    use std::os::windows::fs::OpenOptionsExt;
    if t > 0 {
        if let Ok(f) = File::options().access_mode(0x100).custom_flags(0x02000000 | 0x00200000).open(p) {
            let _ = stamp(&f, t);
        }
    }
}
/// A file to make while unpacking.
pub struct Output {
    path: PathBuf,
    modified: i64,
}
/// The last things to do with a new file: `mark` says where the archive came from, so that
/// Windows is as careful with what was in it.
fn finish(f: File, path: &Path, modified: i64, mark: Option<&[u8]>) -> Result<()> {
    if let Some(m) = mark {
        // Not every drive can keep this.
        let _ = fs::write(zone(path), m);
    }
    // Comes last, because everything before it counts as a change.
    let _ = stamp(&f, modified);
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
        Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => Err(e.into()),
        // USB sticks can't keep such a note, and don't even like the question.
        Err(_) => Ok(None),
    }
}
struct Stage(PathBuf);
impl Stage {
    fn new(dir: &Path) -> Result<Self> {
        let mut b = [0; 16];
        use windows::Win32::Security::Cryptography::*;
        unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok() }
            .map_err(|_| bad())?;
        let p = dir.join(format!(".archive-{:032x}", u128::from_le_bytes(b)));
        fs::create_dir(&p)?;
        // Nobody needs to see it come and go.
        let _ = unsafe { SetFileAttributesW(&long(&p), FILE_ATTRIBUTE_HIDDEN) };
        Ok(Self(p))
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        longpath::clear(&self.0);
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
    /// For something that only knows how far it is.
    fn at(&self, done: u64, name: &str) -> Result<()> {
        (self.ctl.progress)(done.min(self.total), self.total, name);
        self.ctl.check()
    }
    fn step(&self, n: u64, name: &str) -> Result<()> {
        self.ctl.check()?;
        let done = self.done.fetch_add(n, Ordering::Relaxed) + n;
        (self.ctl.progress)(done, self.total, name);
        self.ctl.check()
    }
}
/// Whether the name says that this is an archive.
pub fn is_archive(path: &Path) -> bool {
    const ALL: [&str; 33] = [
        "zip", "7z", "rar", "tar", "tgz", "tbz", "tbz2", "txz", "tzst", "tlz", "gz", "xz", "zst", "bz2", "lz4", "lzma", "lz", "z", "cab", "iso", "img", "jar", "war", "apk", "epub", "xpi", "cpio", "ar", "deb", "rpm", "lha", "lzh", "zipx",
    ];
    path.extension().is_some_and(|e| ALL.iter().any(|a| e.eq_ignore_ascii_case(a)))
}
/// What is in an archive, and how to get at it.
struct Catalog {
    entries: Vec<Entry>,
    links: usize,
    way: Way,
}
enum Way {
    /// A ZIP, with what is known about each entry.
    Zip(Vec<zip::Record>),
    /// Where in the archive the contents of each entry are.
    System(Vec<usize>),
}
/// Whether there is a ZIP in this file, whatever it is called. Those can be looked into anywhere.
/// Everything else is for a process that may crash.
pub fn is_zip(path: &Path) -> bool {
    File::open(path).is_ok_and(|mut f| zip::is(&mut f))
}
/// A program before the ZIP data would be lost if the archive were rewritten.
pub fn has_prefix(path: &Path) -> Result<bool> {
    zip::has_prefix(&mut File::open(path)?)
}
fn catalog(path: &Path, ctl: &Control) -> Result<Catalog> {
    ctl.check()?;
    let mut f = File::open(path)?;
    if !zip::is(&mut f) {
        return foreign(path, ctl);
    }
    let mut records = zip::read(&mut f, ctl)?;
    let all = records.len();
    records.retain(|r| !r.link);
    let links = all - records.len();
    records.retain(|r| !r.entry.path.is_empty());
    let entries = records.iter().map(|v| v.entry.clone()).collect();
    Ok(Catalog { entries, links, way: Way::Zip(records) })
}
fn foreign(path: &Path, ctl: &Control) -> Result<Catalog> {
    let all = system::list(path, ctl)?;
    Ok(Catalog { entries: all.entries, links: all.links, way: Way::System(all.place) })
}
fn implied(entries: Vec<Entry>) -> Result<Vec<Entry>> {
    let mut dirs = HashSet::new();
    let mut out = vec![];
    let mut budget = 256usize << 20;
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
/// Everything in an archive. Names are never encrypted here, so this takes no password.
pub fn list(archive: &Path, ctl: &Control) -> Result<Vec<Entry>> {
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
/// Where everything goes that was chosen, below the folder where it is put together.
#[derive(Default)]
struct Plan {
    folders: Vec<(String, i64)>,
    /// The number of each entry, and its path.
    files: Vec<(usize, String)>,
    total: u64,
}
/// What has a name already.
enum Taken {
    Folder(usize),
    File(usize),
}
impl Plan {
    fn new(entries: &[Entry], only: &[String], conflict: Conflict) -> Result<Plan> {
        let mut plan = Plan::default();
        let mut taken: HashMap<String, Taken> = HashMap::new();
        for e in entries {
            let Some(below) = chosen(&e.path, only) else { continue };
            for (i, _) in below.match_indices('/') {
                taken.entry(key(&below[..i])).or_insert_with(|| {
                    plan.folders.push((below[..i].to_owned(), 0));
                    Taken::Folder(plan.folders.len() - 1)
                });
            }
            if e.is_dir {
                let there = taken.entry(key(below)).or_insert_with(|| {
                    plan.folders.push((below.to_owned(), 0));
                    Taken::Folder(plan.folders.len() - 1)
                });
                if let Taken::Folder(i) = there {
                    plan.folders[*i].1 = e.modified
                }
            }
        }
        for (n, e) in entries.iter().enumerate().filter(|e| !e.1.is_dir) {
            let Some(below) = chosen(&e.path, only) else { continue };
            let mut below = below.to_owned();
            match (taken.get(&key(&below)), conflict) {
                (None, _) => {}
                (Some(Taken::File(_)), Conflict::Skip) => continue,
                (Some(Taken::File(k)), Conflict::Replace) => {
                    plan.total = plan.total.saturating_sub(entries[plan.files[*k].0].size).checked_add(e.size).ok_or(Error::DiskFull)?;
                    plan.files[*k] = (n, below);
                    continue;
                }
                _ => below = numbered(&below, |p| taken.contains_key(&key(p))),
            }
            taken.insert(key(&below), Taken::File(plan.files.len()));
            plan.total = plan.total.checked_add(e.size).ok_or(Error::DiskFull)?;
            plan.files.push((n, below))
        }
        Ok(plan)
    }
}
/// Unpacks what was chosen into a new folder in `near`. That one goes away again with the result,
/// so nothing is there for anybody to see until all of it is.
fn gather(archive: &Path, only: &[String], near: &Path, conflict: Conflict, password: Option<&str>, ctl: &Control) -> Result<(Stage, PathBuf, usize)> {
    let mark = mark(archive)?;
    let mark = mark.as_deref();
    if only.is_empty() && !is_zip(archive) {
        let stage = Stage::new(near)?;
        let tree = stage.0.join("all");
        fs::create_dir(&tree)?;
        if let Some(links) = system::pour(archive, &tree, space(near), mark, ctl)? {
            return Ok((stage, tree, links));
        }
    }
    let mut cat = catalog(archive, ctl)?;
    let mut plan = Plan::new(&cat.entries, only, conflict)?;
    if let Way::Zip(records) = &cat.way {
        // Some ZIP files have something in them that is packed in another way.
        let rare = |(n, _): &&(usize, String)| !records[*n].supported();
        if let Some((n, _)) = plan.files.iter().find(rare) {
            if cat.entries[*n].encrypted {
                return Err(Error::Unreadable("This ZIP file has a kind of password that can\u{2019}t be used here.".into()));
            }
            cat = foreign(archive, ctl)?;
            plan = Plan::new(&cat.entries, only, conflict)?
        }
    }
    if plan.total > space(near) {
        return Err(Error::DiskFull);
    }
    let stage = Stage::new(near)?;
    let tree = stage.0.join("all");
    fs::create_dir(&tree)?;
    for (f, _) in &plan.folders {
        ctl.check()?;
        fs::create_dir_all(tree.join(f))?
    }
    let meter = Meter { ctl, done: AtomicU64::new(0), total: plan.total };
    match &cat.way {
        Way::Zip(records) => {
            let next = AtomicUsize::new(0);
            let stop = AtomicBool::new(false);
            thread::scope(|scope| {
                let mut jobs = vec![];
                for _ in 0..workers().min(plan.files.len()) {
                    jobs.push(scope.spawn(|| -> Result<()> {
                        let mut from = File::open(archive)?;
                        while !stop.load(Ordering::Relaxed) {
                            ctl.check()?;
                            let Some((n, path)) = plan.files.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                            let path = tree.join(path);
                            let done = File::create_new(&path).map_err(Error::from).and_then(|mut to| {
                                zip::extract(&mut from, &records[*n], password, &mut to, &meter)?;
                                finish(to, &path, records[*n].entry.modified, mark)
                            });
                            if done.is_err() {
                                stop.store(true, Ordering::Relaxed);
                                return done;
                            }
                        }
                        Ok(())
                    }))
                }
                let mut result = Ok(());
                for j in jobs {
                    let r = j.join().map_err(|_| bad()).and_then(|r| r);
                    result = result.and(r)
                }
                result
            })?
        }
        Way::System(places) => {
            let mut wanted: HashMap<usize, Vec<Output>> = HashMap::new();
            for (n, path) in &plan.files {
                wanted.entry(places[*n]).or_default().push(Output { path: tree.join(path), modified: cat.entries[*n].modified })
            }
            if !wanted.is_empty() {
                system::extract(archive, &wanted, mark, &meter)?
            }
        }
    }
    // From the inside out, because making something in a folder changes its time.
    for (f, t) in plan.folders.iter().rev() {
        stamp_folder(&tree.join(f), *t)
    }
    ctl.check()?;
    Ok((stage, tree, cat.links))
}
/// Something that was moved to its place.
struct Moved {
    from: PathBuf,
    to: PathBuf,
    /// Where the file waits that was there before.
    old: Option<PathBuf>,
}
/// Moves something to its place. Folders that are there already get what is in this one.
fn place(from: &Path, to: &Path, conflict: Conflict, spare: &Path, done: &mut Vec<Moved>) -> Result<()> {
    let moved = |to: &Path, old| Moved { from: from.into(), to: to.into(), old };
    let there = match fs::symlink_metadata(to) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            move_new(from, to)?;
            done.push(moved(to, None));
            return Ok(());
        }
        Err(e) => return Err(e.into()),
        Ok(m) => m,
    };
    let is_dir = from.is_dir();
    // Only the destination itself was chosen. A junction below it can lead anywhere.
    if is_dir && there.is_dir() && !there.file_type().is_symlink() {
        for e in fs::read_dir(from)? {
            let e = e?;
            place(&e.path(), &to.join(e.file_name()), conflict, spare, done)?;
        }
        // Undo must leave the old folder and its other files alone.
        return Ok(());
    }
    match conflict {
        Conflict::Skip => {}
        Conflict::Replace if !is_dir && !there.is_dir() => {
            let old = spare.join(format!("old-{}", done.len()));
            fs::rename(to, &old)?;
            // Noted first, so the old file comes back if the new one can't take its place.
            done.push(moved(to, Some(old)));
            fs::rename(from, to)?;
        }
        _ => {
            let to = unique(to, is_dir);
            move_new(from, &to)?;
            done.push(moved(&to, None))
        }
    }
    Ok(())
}
/// Moves what was unpacked to its place. All of it gets there, or everything is as before. A cancel
/// only counts before this begins, so it never stops half way.
fn settle(stage: Stage, tree: &Path, dest: &Path, conflict: Conflict, ctl: &Control) -> Result<Vec<PathBuf>> {
    let mut tops = fs::read_dir(tree)?.map(|e| e.map(|e| e.file_name())).collect::<io::Result<Vec<_>>>()?;
    tops.sort();
    ctl.check()?;
    let mut done = vec![];
    let all = tops.iter().try_for_each(|name| place(&tree.join(name), &dest.join(name), conflict, &stage.0, &mut done));
    let Err(error) = all else { return Ok(done.into_iter().map(|m| m.to).collect()) };
    let mut stuck = false;
    for m in done.iter().rev() {
        let _ = move_new(&m.to, &m.from);
        if let Some(old) = &m.old {
            stuck |= fs::rename(old, &m.to).is_err();
        }
    }
    if stuck {
        // The old file is in there, so it has to stay.
        let stage = std::mem::ManuallyDrop::new(stage);
        return Err(Error::Io(format!("An older file couldn\u{2019}t be put back. It is in the folder \u{201c}{}\u{201d} now.", stage.0.display())));
    }
    Err(error)
}
/// What came out of an archive.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Unpacked {
    /// The new files and folders, without what is in those.
    pub paths: Vec<PathBuf>,
    /// How many links were left out. They only lead somewhere where the archive was made.
    pub links: usize,
}
/// Unpacks an archive, or only some of the things in it, into a folder.
pub fn extract(
    archive: &Path,
    only: &[String],
    dest: &Path,
    conflict: Conflict,
    password: Option<&str>,
    ctl: &Control,
) -> Result<Unpacked> {
    let near = dest.ancestors().find(|p| p.is_dir()).unwrap_or(Path::new("."));
    let (stage, tree, links) = gather(archive, only, near, conflict, password, ctl)?;
    fs::create_dir_all(dest)?;
    let paths = settle(stage, &tree, dest, conflict, ctl)?;
    Ok(Unpacked { paths, links })
}
/// What an archive is called without the ending that says so, for a folder with what is in it.
pub fn stem(archive: &Path) -> String {
    let stem = archive.file_stem().unwrap_or_default().to_string_lossy();
    let short = stem.len().checked_sub(4).filter(|n| *n > 0 && stem.is_char_boundary(*n) && stem[*n..].eq_ignore_ascii_case(".tar"));
    safe_name(&stem[..short.unwrap_or(stem.len())])
}
/// Unpacks an archive next to it. If there is only one thing in it, that is what appears there.
/// Several get a folder with the name of the archive, so they don't end up all over the place.
pub fn extract_here(archive: &Path, password: Option<&str>, ctl: &Control) -> Result<Unpacked> {
    let dir = parent(archive);
    let (_stage, tree, links) = gather(archive, &[], dir, Conflict::KeepBoth, password, ctl)?;
    let some = fs::read_dir(&tree)?.take(2).collect::<io::Result<Vec<_>>>()?;
    let (from, to) = match &some[..] {
        [one] => (one.path(), unique(&dir.join(one.file_name()), one.path().is_dir())),
        _ => (tree, unique(&dir.join(stem(archive)), true)),
    };
    move_new(&from, &to)?;
    Ok(Unpacked { paths: vec![to], links })
}
struct Source {
    path: PathBuf,
    entry: Entry,
    modified: Option<SystemTime>,
}
/// Files that somebody worked on while they were read, such as the log of a program that runs. The
/// archive is good, but it may not have all of them, or a mix of old and new.
fn not_the_same(input: &[Source], ctl: &Control) -> Result<Vec<PathBuf>> {
    let mut out = vec![];
    for s in input.iter().filter(|s| !s.entry.is_dir) {
        ctl.check()?;
        // One that is gone by now was read completely.
        let Ok(m) = fs::metadata(&s.path) else { continue };
        if m.is_dir() || m.len() != s.entry.size || m.modified().ok() != s.modified {
            out.push(s.path.clone());
        }
    }
    Ok(out)
}
/// Everything that goes into an archive, and how many links to folders don't. What a link to a file
/// leads to goes in there instead of it.
fn sources(paths: &[PathBuf], folder: &str, ctl: &Control) -> Result<(Vec<Source>, usize)> {
    let mut items = vec![];
    let mut links = 0;
    let mut pending: Vec<(PathBuf, String)> = vec![];
    let named = |name: &std::ffi::OsStr, folder: &str| {
        let name = safe_name(&name.to_string_lossy());
        if folder.is_empty() { name } else { format!("{folder}/{name}") }
    };
    for path in paths.iter().rev() {
        let name = path.file_name().ok_or_else(|| Error::Io("A whole drive can\u{2019}t go into an archive. Choose the folders on it.".into()))?;
        pending.push((path.clone(), named(name, folder)))
    }
    while let Some((path, name)) = pending.pop() {
        ctl.check()?;
        let mut m = fs::symlink_metadata(&path).map_err(|e| reading(&path, e))?;
        if m.file_type().is_symlink() {
            match fs::metadata(&path) {
                Ok(to) if !to.is_dir() => m = to,
                _ => {
                    links += 1;
                    continue;
                }
            }
        }
        if m.is_dir() {
            let from = pending.len();
            for child in fs::read_dir(&path).map_err(|e| reading(&path, e))? {
                let child = child?;
                pending.push((child.path(), named(&child.file_name(), &name)))
            }
            // The last one comes out first.
            pending[from..].reverse()
        }
        items.push(Source {
            path,
            modified: m.modified().ok(),
            entry: Entry {
                path: name,
                is_dir: m.is_dir(),
                size: if m.is_dir() { 0 } else { m.len() },
                modified: time(&m),
                ..Entry::default()
            },
        })
    }
    Ok((items, links))
}
/// What to know about a new archive.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Packed {
    /// How many links to folders were left out.
    pub links: usize,
    /// Files that changed while they were read.
    pub changed: Vec<PathBuf>,
}
/// Makes an archive.
pub fn create(
    dest: &Path,
    paths: &[PathBuf],
    format: Format,
    level: Level,
    password: Option<&str>,
    ctl: &Control,
) -> Result<Packed> {
    ctl.check()?;
    if fs::symlink_metadata(dest).is_ok() {
        return Err(Error::Io("There is something else with that name already.".into()));
    }
    if password.is_some() && format != Format::Zip {
        return Err(Error::Io("Only ZIP files can have a password.".into()));
    }
    let (input, links) = sources(paths, "", ctl)?;
    let stage = Stage::new(parent(dest))?;
    let tmp = stage.0.join(format!("new.{}", format.ext()));
    let changed = match format {
        Format::Zip => zip::write(&tmp, input, level, password, None, ctl)?.1,
        Format::SevenZ => seven::create(&tmp, input, level, ctl)?,
        _ => {
            system::create(&tmp, &input, format, level, ctl)?;
            not_the_same(&input, ctl)?
        }
    };
    ctl.check()?;
    move_new(&tmp, dest)?;
    Ok(Packed { links, changed })
}
/// What came into a ZIP file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Added {
    /// What is new in it. Only the folder is named for something in a new one.
    pub paths: Vec<String>,
    /// How many links were left out.
    pub links: usize,
    /// Files that changed while they were read.
    pub changed: Vec<PathBuf>,
}
/// Puts files and folders into a folder of a ZIP file, which has an empty name at the top.
pub fn add_to_zip(
    archive: &Path,
    folder: &str,
    paths: &[PathBuf],
    conflict: Conflict,
    ctl: &Control,
) -> Result<Added> {
    ctl.check()?;
    let (input, links) = sources(paths, folder, ctl)?;
    let (mut paths, mut changed) = (vec![], vec![]);
    replaced(archive, ctl, |new| {
        (paths, changed) = zip::write(new, input, Level::Normal, None, Some((archive, conflict)), ctl)?;
        Ok(())
    })?;
    Ok(Added { paths, links, changed })
}
/// Something to do with what is in a ZIP file. All paths are the ones that [`list`] has.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Change {
    Remove(Vec<String>),
    /// What things are called now, and what they should be called.
    Rename(Vec<(String, String)>),
    NewFolder(String),
}
/// Changes a ZIP file without unpacking anything. So this needs no password, and takes no longer
/// than copying the file.
pub fn change_zip(archive: &Path, change: &Change, ctl: &Control) -> Result<()> {
    // The part of a path below another one, with the slash in front.
    let below = |path: &str, top: &str| path.strip_prefix(top).filter(|r| r.is_empty() || r.starts_with('/')).map(str::to_owned);
    let valid = |p: &str| !p.is_empty() && clean(p).is_ok_and(|s| s == p);
    match change {
        Change::NewFolder(p) if !valid(p) => return Err(unsafe_path()),
        Change::Rename(names) if names.iter().any(|(_, p)| !valid(p)) => return Err(unsafe_path()),
        _ => {}
    }
    replaced(archive, ctl, |new| match change {
        Change::Remove(gone) => zip::change(archive, new, &|p| gone.iter().all(|g| below(p, g).is_none()).then(|| p.to_owned()), ctl),
        Change::Rename(names) => {
            // The longest one that fits, as something in a renamed folder can have a new name too.
            let name = |p: &str| names.iter().filter_map(|(a, b)| Some((a, b, below(p, a)?))).max_by_key(|n| n.0.len()).map(|(_, b, rest)| format!("{b}{rest}"));
            zip::change(archive, new, &|p| Some(name(p).unwrap_or_else(|| p.to_owned())), ctl)
        }
        Change::NewFolder(path) => {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            let entry = Entry { path: path.clone(), is_dir: true, modified: now, ..Entry::default() };
            let made = zip::write(new, vec![Source { path: PathBuf::new(), entry, modified: None }], Level::Normal, None, Some((archive, Conflict::Skip)), ctl)?.0;
            if made.is_empty() { Err(Error::Io("There is something else with that name already.".into())) } else { Ok(()) }
        }
    })
}
/// Puts a finished file in the place of another one. It stays the same file for everybody: the day
/// it was made, who may open it, and so on. `spare` is a free name next to the new one, where the
/// old one can wait. After an error the old one is still in its place, unless something kept it from
/// going back there. Then it is at `spare`, so nobody should clean up there.
pub fn swap(at: &Path, new: &Path, spare: &Path) -> io::Result<()> {
    if unsafe { ReplaceFileW(&long(at), &long(new), &long(spare), REPLACEFILE_IGNORE_MERGE_ERRORS, None, None) }.is_ok() {
        return Ok(());
    }
    // This can fail halfway, with the old one out of the way already. Programs that look at every
    // new file let go of it after a moment.
    for _ in 0..30 {
        if at.exists() || fs::rename(spare, at).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // Not every drive can do it that way.
    fs::rename(new, at)
}

/// Puts what `make` writes in place of an archive, once it is complete.
fn replaced(archive: &Path, ctl: &Control, make: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let before = fs::metadata(archive)?;
    let stage = Stage::new(parent(archive))?;
    let new = stage.0.join("new.zip");
    make(&new)?;
    if let Some(b) = mark(archive)? {
        let _ = fs::write(zone(&new), b);
    }
    ctl.check()?;
    let now = fs::metadata(archive)?;
    if now.len() != before.len() || now.modified()? != before.modified()? || now.created()? != before.created()? {
        return Err(changed(archive));
    }
    let done = swap(archive, &new, &stage.0.join("old.zip"));
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    if done.is_err() && !archive.exists() {
        // The old and the new one are both in there, so it has to stay.
        let dir = std::mem::ManuallyDrop::new(stage);
        let _ = unsafe { SetFileAttributesW(&long(&dir.0), FILE_ATTRIBUTE_NORMAL) };
        return Err(Error::Io(format!("Another program got in the way. \u{201c}{name}\u{201d} is in the folder \u{201c}{}\u{201d} now.", dir.0.display())));
    }
    done.map_err(|e| {
        match e.raw_os_error() {
            Some(32 | 33) => Error::Io(format!("Another program is using \u{201c}{name}\u{201d}.")),
            Some(5) => Error::Io(format!("You don\u{2019}t have permission to change \u{201c}{name}\u{201d}.")),
            _ => e.into(),
        }
    })
}
#[cfg(test)]
mod tests;
