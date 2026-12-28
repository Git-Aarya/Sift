//! Copying, moving, deleting and restoring files, safely and quickly.
//!
//! One rule comes before speed: no data is ever lost. A source is removed only once its copy is
//! complete, nothing is replaced unless someone said so, links are never followed when deleting,
//! and stopping halfway leaves every file either whole or absent.
//!
//! Nothing here shows a window. Questions go to a [`Watcher`], which may take minutes to answer.

use std::path::{Path, PathBuf};

pub mod bin;
mod mark;
pub mod twins;

pub use mark::{now, touched_since, Mark};

/// Shown to people, so the text is plain and complete.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Error {
    NotFound,
    /// Windows refused. The app offers to try again with administrator rights.
    Denied,
    /// Another program has it open.
    InUse,
    DiskFull,
    /// Larger than the destination's file system allows (4 GB on FAT32).
    TooBig,
    /// A drive or network place that went away.
    Offline,
    /// A folder can't go inside itself.
    IntoItself,
    BadName,
    /// The Recycle Bin can't take it: too large, or the drive has none.
    NoBin,
    /// Somebody stopped it.
    Stopped,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::NotFound => "It isn't there any more.",
            Error::Denied => "You don't have permission to change this.",
            Error::InUse => "Another program is using it.",
            Error::DiskFull => "There isn't enough free space.",
            Error::TooBig => "It's too large for that drive's file system.",
            Error::Offline => "The drive or network place isn't available.",
            Error::IntoItself => "A folder can't be put inside itself.",
            Error::BadName => "That name can't be used on this drive.",
            Error::NoBin => "The Recycle Bin can't take this.",
            Error::Stopped => "It was stopped.",
            Error::Other(m) => m,
        })
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Progress {
    pub bytes: u64,
    pub total_bytes: u64,
    pub files: u64,
    pub total_files: u64,
    /// The totals are still growing.
    pub counting: bool,
}

/// Two files want the same name. Folders are never asked about: they are merged.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Clash {
    pub source: PathBuf,
    pub dest: PathBuf,
    pub source_size: u64,
    pub dest_size: u64,
    /// FILETIME ticks, UTC.
    pub source_modified: u64,
    pub dest_modified: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Answer {
    Replace,
    Skip,
    KeepBoth,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Retry {
    Again,
    Skip,
    Stop,
}

/// Connects a running job to whoever started it. Called from several threads, and never by two at
/// once for `clash` and `trouble`, so people see one question at a time.
pub trait Watcher: Sync {
    /// Called at most about 20 times a second.
    fn progress(&self, p: Progress, current: &Path);
    fn clash(&self, c: &Clash) -> Answer;
    fn trouble(&self, path: &Path, e: &Error) -> Retry;
    /// Called between files and at least every few megabytes. Blocks while the job is paused.
    /// False means stop.
    fn go_on(&self) -> bool;
}

/// What a finished or stopped job did.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Report {
    /// What each item in the request became, as (source, result). Undo works from this, so it
    /// holds nothing that existed before the job. Something that was moved is only listed when
    /// none of it is left where it was. A copied folder is listed even when parts of it failed.
    pub done: Vec<(PathBuf, PathBuf)>,
    /// What went into folders that were already there, and the parts that did get to the other
    /// side when a move ended early, as (source, result).
    pub merged: Vec<(PathBuf, PathBuf)>,
    /// Existing files that were replaced, which undo can't bring back.
    pub replaced: u64,
    pub skipped: u64,
    pub failed: Vec<(PathBuf, Error)>,
    pub files: u64,
    pub bytes: u64,
    pub stopped: bool,
}

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, Metadata},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::sync_channel,
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::*,
        System::{Ioctl::*, IO::DeviceIoControl},
    },
};
fn code(c: u32) -> Error {
    match c {
        2 | 3 => Error::NotFound,
        5 | 1314 | 19 => Error::Denied,
        32 | 33 | 1224 => Error::InUse,
        39 | 112 => Error::DiskFull,
        223 => Error::TooBig,
        15 | 21 | 53 | 55 | 64 | 67 | 1167 | 1231 => Error::Offline,
        87 | 123 | 161 | 206 | 267 => Error::BadName,
        80 | 183 => Error::Other("There is something else with that name.".into()),
        145 => Error::Other("There is still something in this folder.".into()),
        _ => Error::Other(format!(
            "Windows could not complete this operation (error {c})."
        )),
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        code(e.raw_os_error().unwrap_or(1) as u32)
    }
}
impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        let c = e.code().0 as u32;
        // The shell's copy engine has numbers of its own, which overlap with Windows' usual ones.
        if c >> 16 & 0x7ff == 0x27 {
            return match c & 0xffff {
                0x02 | 0x21 | 0x22 => Error::Denied,
                0x23 | 0x24 => Error::NotFound,
                0x25 | 0x26 => Error::Offline,
                0x27 | 0x28 => Error::InUse,
                0x35..=0x3a => Error::NoBin,
                n => Error::Other(format!("Windows could not complete this operation (shell error {n:#x}).")),
            };
        }
        code(c & 65535)
    }
}
fn plain(p: &Path) -> PathBuf {
    let Some(s) = p.to_str() else { return p.into() };
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}").into();
    }
    if let Some(path) = s
        .strip_prefix(r"\\?\")
        .filter(|v| v.as_bytes().get(1) == Some(&b':'))
    {
        return path.into();
    }
    p.into()
}
fn parent(p: &Path) -> &Path {
    p.parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
fn wide(p: &Path) -> Result<HSTRING, Error> {
    use std::os::windows::ffi::OsStrExt;
    let abs = std::path::absolute(p)?;
    let w: Vec<u16> = abs.as_os_str().encode_wide().collect();
    if w.contains(&0) {
        return Err(Error::BadName);
    }
    let name = if w.starts_with(&[92, 92, 63, 92]) {
        w
    } else if w.starts_with(&[92, 92]) {
        r"\\?\UNC\"
            .encode_utf16()
            .chain(w[2..].iter().copied())
            .collect()
    } else {
        r"\\?\".encode_utf16().chain(w).collect()
    };
    Ok(HSTRING::from_wide(&name))
}
fn handle(f: &File) -> HANDLE {
    HANDLE(f.as_raw_handle())
}
fn open_link(p: &Path, access: u32) -> io::Result<File> {
    File::options()
        .access_mode(access)
        .custom_flags(0x02000000 | 0x00200000)
        .open(p)
}
fn surrogate(p: &Path, m: &Metadata) -> Result<bool, Error> {
    if m.file_attributes() & 0x400 == 0 {
        return Ok(false);
    }
    let f = open_link(p, 0x80)?;
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    unsafe {
        GetFileInformationByHandleEx(
            handle(&f),
            FileAttributeTagInfo,
            (&mut info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            size_of_val(&info) as u32,
        )?
    }
    Ok(info.ReparseTag & 0x20000000 != 0)
}
fn same(a: &Path, b: &Path) -> bool {
    a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
}
fn real(p: &Path) -> Result<PathBuf, Error> {
    let abs = std::path::absolute(p)?;
    let mut names = vec![];
    let mut tail = abs.as_path();
    loop {
        match fs::canonicalize(tail) {
            Ok(mut base) => {
                for name in names.into_iter().rev() {
                    base.push(name)
                }
                return Ok(plain(&base));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                names.push(tail.file_name().ok_or(Error::BadName)?);
                tail = tail.parent().ok_or(Error::BadName)?
            }
            Err(e) => return Err(e.into()),
        }
    }
}
fn safe_root(path: &Path) -> Result<(), Error> {
    if path.file_name().is_none()
        || path
            .components()
            .any(|v| matches!(v, std::path::Component::ParentDir))
    {
        return Err(Error::Denied);
    }
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() || surrogate(path, &m)? {
        return Ok(());
    }
    let root = real(path)?;
    if root.parent().is_none() {
        return Err(Error::Denied);
    }
    for var in ["SystemRoot", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(var) {
            let guard = real(Path::new(&v))?;
            if guard.ancestors().any(|p| same(p, &root)) {
                return Err(Error::Denied);
            }
        }
    }
    Ok(())
}
pub fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() || name.ends_with(['.', ' ']) {
        return Some("Use a name that does not end in a dot or space.");
    }
    if name.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c)) {
        return Some("This name contains a character Windows cannot use.");
    }
    if name.encode_utf16().count() > 255 {
        return Some("This name is too long.");
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(p)
            .is_some_and(|s| s.chars().count() == 1 && "123456789¹²³".contains(s))
    }) {
        return Some("Windows reserves this name.");
    }
    None
}
fn numbered(p: &Path, is_dir: bool, copy: bool) -> PathBuf {
    let stem = if is_dir { p.file_name() } else { p.file_stem() }.unwrap_or_default();
    for i in if copy { 1u64.. } else { 2u64.. } {
        let mut name = stem.to_owned();
        if copy {
            name.push(" - Copy")
        }
        if i > 1 {
            name.push(format!(" ({i})"))
        }
        if !is_dir {
            if let Some(ext) = p.extension() {
                name.push(".");
                name.push(ext)
            }
        }
        let candidate = p.with_file_name(name);
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    p.to_owned()
}
pub fn free_name(p: &Path) -> PathBuf {
    if fs::symlink_metadata(p).is_ok() {
        numbered(p, p.is_dir(), false)
    } else {
        p.to_owned()
    }
}
fn unique(dir: &Path) -> Result<PathBuf, Error> {
    use windows::Win32::Security::Cryptography::*;
    let mut b = [0; 16];
    unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok()? }
    Ok(dir.join(format!(".op-{:032x}", u128::from_le_bytes(b))))
}
fn rename(src: &Path, dest: &Path, replace: bool) -> Result<(), Error> {
    unsafe {
        MoveFileExW(
            &wide(src)?,
            &wide(dest)?,
            if replace {
                MOVEFILE_REPLACE_EXISTING
            } else {
                MOVE_FILE_FLAGS(0)
            },
        )?
    }
    Ok(())
}
/// Gives many files new names at once, each within its folder. Names may trade places. When one of
/// them can't be changed, all of them keep their names.
pub fn rename_all(pairs: &[(PathBuf, PathBuf)]) -> Result<(), (usize, Error)> {
    rename_all_with(pairs, &mut |_, _| true)
}
/// The same, saying how many of how many steps are done. Answering `false` takes everything back.
pub fn rename_all_with(
    pairs: &[(PathBuf, PathBuf)],
    step: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<(), (usize, Error)> {
    // Most of the time all files are in one folder, which only has to be looked up once.
    let mut folders: HashMap<PathBuf, String> = HashMap::new();
    let mut key = |p: &Path| -> Result<(String, String), Error> {
        let dir = parent(p);
        let folder = match folders.get(dir) {
            Some(f) => f.clone(),
            None => {
                let f = real(dir)?.to_string_lossy().to_lowercase();
                folders.insert(dir.to_owned(), f.clone());
                f
            }
        };
        let name = p.file_name().ok_or(Error::BadName)?;
        let whole = Path::new(&folder).join(name.to_string_lossy().to_lowercase());
        Ok((folder, whole.to_string_lossy().into_owned()))
    };
    let mut srcs = HashSet::new();
    let mut dests = HashSet::new();
    let mut to = vec![];
    for (i, (a, b)) in pairs.iter().enumerate() {
        let (from_dir, from_key) = key(a).map_err(|e| (i, e))?;
        let (to_dir, to_key) = key(b).map_err(|e| (i, e))?;
        if b.file_name()
            .and_then(|s| s.to_str())
            .is_none_or(|n| name_problem(n).is_some())
            || from_dir != to_dir
        {
            return Err((i, Error::BadName));
        }
        safe_root(a).map_err(|e| (i, e))?;
        if !srcs.insert(from_key) || !dests.insert(to_key.clone()) {
            return Err((i, Error::BadName));
        }
        to.push(to_key);
    }
    for (i, ((_, b), key)) in pairs.iter().zip(&to).enumerate() {
        if !srcs.contains(key) && fs::symlink_metadata(b).is_ok() {
            return Err((i, Error::BadName));
        }
    }
    let overlap = !srcs.is_disjoint(&dests);
    // Through names nobody has, when some of the new names are still in use.
    let planned: Vec<(&Path, &Path, PathBuf)> = pairs
        .iter()
        .enumerate()
        .map(|(i, (a, b))| {
            let tmp = if overlap { unique(parent(a)).map_err(|e| (i, e))? } else { PathBuf::new() };
            Ok((a.as_path(), b.as_path(), tmp))
        })
        .collect::<Result<_, (usize, Error)>>()?;
    let total = planned.len() * (1 + usize::from(overlap));
    let mut history: Vec<(&Path, &Path)> = vec![];
    for phase in 0..=usize::from(overlap) {
        for (i, (from, to, tmp)) in planned.iter().enumerate() {
            let (a, b): (&Path, &Path) = if !overlap {
                (from, to)
            } else if phase == 0 {
                (from, tmp)
            } else {
                (tmp, to)
            };
            let done = history.len();
            let go_on = !done.is_multiple_of(32) || step(done, total);
            let tried = if go_on { rename(a, b, false) } else { Err(Error::Stopped) };
            if let Err(e) = tried {
                for (a, b) in history.into_iter().rev() {
                    // Another program can get in the way of this too. Then people have to know
                    // where their file is.
                    if rename(b, a, false).is_err() {
                        let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        let text = format!("{e} “{}” couldn't get its name back and is called “{}” now.", name(a), name(b));
                        return Err((i, Error::Other(text)));
                    }
                }
                return Err((i, e));
            }
            history.push((a, b))
        }
    }
    Ok(())
}
/// Deletes what is open here, at once and whatever it is called by now.
fn delete_open(f: &File) -> windows::core::Result<()> {
    let flags = FILE_DISPOSITION_INFO_EX_FLAGS(
        FILE_DISPOSITION_FLAG_DELETE.0
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
    );
    unsafe {
        SetFileInformationByHandle(
            handle(f),
            FileDispositionInfoEx,
            (&flags as *const FILE_DISPOSITION_INFO_EX_FLAGS).cast(),
            4,
        )
    }
}
/// Opens something that is being moved to another drive, until the end. Nobody can write to it
/// meanwhile, and what gets deleted is this very file, even if another one has its name by then.
/// When it can't be deleted, this fails before anything was copied.
fn hold(t: &Task) -> Result<File, Error> {
    const READ_AND_DELETE: u32 = 0x80000000 | 0x10000;
    let flags = 0x02000000 | if t.link { 0x00200000 } else { 0 };
    let open = |access| {
        File::options()
            .access_mode(access)
            .share_mode(1 | 4)
            .custom_flags(flags)
            .open(&t.src)
    };
    // Changing attributes is only needed for some files on some drives.
    Ok(open(READ_AND_DELETE | 0x100).or_else(|_| open(READ_AND_DELETE))?)
}
/// Deletes a file that [`hold`] opened.
fn release(f: &File) -> Result<(), Error> {
    if delete_open(f).is_ok() {
        return Ok(());
    }
    // USB sticks and some network places only know the old way, which minds read-only files.
    let h = handle(f);
    unsafe {
        let mut basic = FILE_BASIC_INFO::default();
        let size = size_of_val(&basic) as u32;
        let read_only = GetFileInformationByHandleEx(h, FileBasicInfo, (&mut basic as *mut FILE_BASIC_INFO).cast(), size).is_ok() && basic.FileAttributes & 1 != 0;
        let mut set = |on: bool| {
            basic.FileAttributes = if on { basic.FileAttributes | 1 } else { (basic.FileAttributes & !1).max(128) };
            SetFileInformationByHandle(h, FileBasicInfo, (&basic as *const FILE_BASIC_INFO).cast(), size)
        };
        if read_only {
            let _ = set(false);
        }
        let gone = FILE_DISPOSITION_INFO { DeleteFile: true };
        let r = SetFileInformationByHandle(h, FileDispositionInfo, (&gone as *const FILE_DISPOSITION_INFO).cast(), size_of_val(&gone) as u32);
        if r.is_err() && read_only {
            let _ = set(true);
        }
        Ok(r?)
    }
}
#[link(name = "ntdll", kind = "raw-dylib")]
extern "system" {
    fn NtFlushBuffersFileEx(
        file: HANDLE,
        flags: u32,
        parameters: *const std::ffi::c_void,
        size: u32,
        status: *mut [usize; 2],
    ) -> i32;
}
/// Brings a file from memory to its drive, together with its name. The drive may still keep it in
/// a memory of its own, and all others that came this way, until this is called with `sure`.
fn settle(p: &Path, sure: bool) -> Result<(), Error> {
    let attributes = fs::symlink_metadata(p)?.file_attributes();
    let read_only = attributes & 1 != 0;
    let set = |a: u32| unsafe { SetFileAttributesW(&wide(p)?, FILE_FLAGS_AND_ATTRIBUTES(a)).map_err(Error::from) };
    if read_only {
        set((attributes & !1).max(128))?;
    }
    let r = match File::options().access_mode(0x40000000).open(p) {
        // Where the drive can't be told to take its time, this is as quick as the other way.
        Ok(f) if !sure && unsafe { NtFlushBuffersFileEx(handle(&f), 2, std::ptr::null(), 0, &mut [0; 2]) } >= 0 => Ok(()),
        Ok(f) => f.sync_all(),
        Err(e) => Err(e),
    };
    if read_only {
        set(attributes)?;
    }
    match r {
        // Not everything can do this, and not everybody may write to what they can create.
        Err(e) if !matches!(e.raw_os_error(), Some(1 | 5 | 50)) => Err(e.into()),
        _ => Ok(()),
    }
}
fn dispose(p: &Path, is_dir: bool) -> Result<(), Error> {
    for retry in 0..5 {
        if open_link(p, 0x10000).is_ok_and(|f| delete_open(&f).is_ok()) {
            return Ok(());
        }
        let m = fs::symlink_metadata(p)?;
        let readonly = m.permissions().readonly() && !surrogate(p, &m)?;
        if readonly {
            unsafe {
                SetFileAttributesW(
                    &wide(p)?,
                    FILE_FLAGS_AND_ATTRIBUTES(m.file_attributes() & !1),
                )?
            }
        }
        let r = if is_dir {
            fs::remove_dir(p)
        } else {
            fs::remove_file(p)
        };
        if let Err(e) = r {
            if readonly {
                unsafe {
                    let _ = SetFileAttributesW(
                        &wide(p)?,
                        FILE_FLAGS_AND_ATTRIBUTES(m.file_attributes()),
                    );
                }
            }
            if retry < 4 && matches!(e.raw_os_error(), Some(145 | 5 | 32)) {
                thread::sleep(Duration::from_millis(25));
                continue;
            }
            return Err(e.into());
        }
        return Ok(());
    }
    Err(Error::Denied)
}
fn volume(p: &Path) -> Result<HSTRING, Error> {
    let mut buf = vec![0; 32768];
    unsafe { GetVolumePathNameW(&wide(p)?, &mut buf)? };
    Ok(HSTRING::from_wide(
        &buf[..buf.iter().position(|v| *v == 0).ok_or(Error::Offline)?],
    ))
}
/// Whether moving something into a folder only changes names, because both are on the same drive.
/// The letter doesn't say so: a folder can lead to another drive.
pub fn same_drive(p: &Path, into: &Path) -> bool {
    let of = |p: &Path| real(p).and_then(|p| volume(&p)).map(|v| v.to_string_lossy().to_lowercase());
    matches!((of(parent(p)), of(into)), (Ok(a), Ok(b)) if a == b)
}
fn threads(p: &Path) -> usize {
    let Ok(root) = volume(p) else { return 1 };
    if unsafe { GetDriveTypeW(&root) } == 4 {
        return 4;
    }
    let mut guid = [0; 128];
    if unsafe { GetVolumeNameForVolumeMountPointW(&root, &mut guid) }.is_err() {
        return 1;
    }
    let name = String::from_utf16_lossy(&guid);
    let name = name.trim_end_matches(['\0', '\\']);
    let Ok(f) = File::options().access_mode(0).open(name) else {
        return 1;
    };
    let q = [StorageDeviceSeekPenaltyProperty.0 as u32, 0, 0];
    let mut info = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut n = 0;
    if unsafe {
        DeviceIoControl(
            handle(&f),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(q.as_ptr().cast()),
            12,
            Some((&mut info as *mut DEVICE_SEEK_PENALTY_DESCRIPTOR).cast()),
            size_of_val(&info) as u32,
            Some(&mut n),
            None,
        )
    }
    .is_ok()
        && !info.IncursSeekPenalty
    {
        8
    } else {
        1
    }
}
fn link_copy(src: &Path, dest: &Path) -> Result<(), Error> {
    let input = open_link(src, 0x80)?;
    let mut data = vec![0u8; 16384];
    let mut n = 0;
    unsafe {
        DeviceIoControl(
            handle(&input),
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(data.as_mut_ptr().cast()),
            data.len() as u32,
            Some(&mut n),
            None,
        )?
    }
    if n < 8
        || !matches!(
            u32::from_le_bytes([data[0], data[1], data[2], data[3]]),
            0xa0000003 | 0xa000000c
        )
    {
        return Err(Error::Denied);
    }
    fs::create_dir(dest)?;
    let result = (|| {
        let f = open_link(dest, 0x40000000)?;
        let mut used = 0;
        unsafe {
            DeviceIoControl(
                handle(&f),
                FSCTL_SET_REPARSE_POINT,
                Some(data.as_ptr().cast()),
                n,
                None,
                0,
                Some(&mut used),
                None,
            )?
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir(dest);
    }
    result
}

struct Job<'a> {
    w: &'a dyn Watcher,
    stop: AtomicBool,
    ask: Mutex<()>,
    report: Mutex<Report>,
    state: Mutex<(Progress, Instant)>,
}
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
impl<'a> Job<'a> {
    fn new(w: &'a dyn Watcher) -> Self {
        Self {
            w,
            stop: AtomicBool::new(false),
            ask: Mutex::new(()),
            report: Mutex::default(),
            state: Mutex::new((
                Progress {
                    counting: true,
                    ..Default::default()
                },
                Instant::now() - Duration::from_secs(1),
            )),
        }
    }
    fn active(&self) -> bool {
        if !self.stop.load(Ordering::Relaxed) && self.w.go_on() {
            true
        } else {
            self.stop.store(true, Ordering::Relaxed);
            false
        }
    }
    fn progress(&self, p: &Path, bytes: u64, files: u64) {
        let mut state = lock(&self.state);
        state.0.bytes += bytes;
        state.0.files += files;
        if state.1.elapsed() >= Duration::from_millis(50) {
            state.1 = Instant::now();
            self.w.progress(state.0, p)
        }
    }
    fn count(&self, bytes: u64) {
        let mut state = lock(&self.state);
        state.0.total_bytes = state.0.total_bytes.saturating_add(bytes);
        state.0.total_files += 1
    }
    fn fail(&self, p: &Path, e: Error) {
        lock(&self.report).failed.push((plain(p), e))
    }
    fn retry(&self, p: &Path, e: Error) -> bool {
        if !self.active() {
            return false;
        }
        let _ask = lock(&self.ask);
        match self.w.trouble(p, &e) {
            Retry::Again => return true,
            Retry::Stop => self.stop.store(true, Ordering::Relaxed),
            Retry::Skip => {}
        }
        self.fail(p, e);
        false
    }
    fn finish(self) -> Report {
        let mut r = self.report.into_inner().unwrap_or_default();
        r.stopped = self.stop.load(Ordering::Relaxed);
        let mut p = lock(&self.state).0;
        p.counting = false;
        p.bytes = r.bytes;
        p.files = r.files;
        self.w.progress(p, Path::new(""));
        r
    }
}
struct Callback<'a> {
    job: &'a Job<'a>,
    path: &'a Path,
    last: u64,
}
unsafe extern "system" fn notify(
    msg: *const COPYFILE2_MESSAGE,
    context: *const std::ffi::c_void,
) -> COPYFILE2_MESSAGE_ACTION {
    let ctx = &mut *(context as *mut Callback);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if (*msg).Type == COPYFILE2_CALLBACK_CHUNK_FINISHED {
            let n = (*msg).Info.ChunkFinished.uliTotalBytesTransferred;
            ctx.job.progress(ctx.path, n.saturating_sub(ctx.last), 0);
            ctx.last = n;
        }
        ctx.job.active()
    }));
    if matches!(result, Ok(true)) {
        COPYFILE2_PROGRESS_CONTINUE
    } else {
        ctx.job.stop.store(true, Ordering::Relaxed);
        COPYFILE2_PROGRESS_CANCEL
    }
}
struct Task {
    src: PathBuf,
    dst: PathBuf,
    replace: bool,
    moving: bool,
    merged: bool,
    size: u64,
    link: bool,
    is_dir: bool,
    network: bool,
    top: bool,
}
fn cache_pressure(n: u64) -> bool {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut m).is_ok() && n >= m.ullTotalPhys / 2 }
}
/// Files that were copied in a move to another drive. They can be deleted where they were as soon
/// as the copies are safe, and making sure of that is a lot quicker for many at once.
#[derive(Default)]
struct Batch {
    files: Vec<(Task, File)>,
    bytes: u64,
}
impl Batch {
    fn add(&mut self, t: Task, held: File, j: &Job) {
        self.bytes += t.size;
        self.files.push((t, held));
        if self.files.len() >= 64 || self.bytes >= 64 << 20 {
            self.finish(j)
        }
    }
    fn finish(&mut self, j: &Job) {
        self.bytes = 0;
        let files = std::mem::take(&mut self.files);
        let last = files.iter().rposition(|(t, _)| !t.link && !t.is_dir);
        // All of them first. Whatever fails here still has its original.
        let safe: Vec<bool> = (files.iter().enumerate())
            .map(|(i, (t, _))| {
                let r = if t.link || t.is_dir { Ok(()) } else { settle(&t.dst, Some(i) == last) };
                r.map_err(|e| {
                    if !t.replace {
                        let _ = dispose(&t.dst, t.is_dir);
                    }
                    j.fail(&t.src, e)
                })
                .is_ok()
            })
            .collect();
        // The last one speaks for the drive.
        let sure = last.is_none_or(|i| safe[i]);
        for ((t, held), safe) in files.into_iter().zip(safe) {
            if !safe {
                continue;
            }
            if !sure && settle(&t.dst, true).is_err() {
                j.fail(&t.src, Error::Offline);
                continue;
            }
            let all = loop {
                let Err(e) = release(&held) else { break true };
                if !j.retry(&t.src, e) {
                    break false;
                }
            };
            completed(t, j, all)
        }
    }
}
/// Copies one file to its place. In a move this returns the original, still open, to be deleted
/// once the copy is safe.
fn copy_file(t: &Task, j: &Job) -> Result<Option<File>, Error> {
    // A second name costs as much as copying a small file does. A new small file goes straight to
    // its place, and is removed again if it couldn't be finished.
    let direct = !t.replace && !t.moving && !t.link && !t.is_dir && t.size < 4 << 20;
    let tmp = if direct {
        t.dst.clone()
    } else {
        unique(parent(&t.dst))?
    };
    let held = if t.moving { Some(hold(t)?) } else { None };
    let mut cb = Callback {
        job: j,
        path: &t.src,
        last: 0,
    };
    let mut flags = COPY_FILE_FAIL_IF_EXISTS | COPY_FILE_COPY_SYMLINK;
    // Bypassing the cache was much slower on local SSDs for a 2 GiB file.
    // Reserve it for copies that would displace a large fraction of RAM.
    if t.size >= 256 << 20 && !t.network && cache_pressure(t.size) {
        flags |= COPY_FILE_NO_BUFFERING
    }
    let params = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: flags,
        pProgressRoutine: Some(notify),
        pvCallbackContext: (&mut cb as *mut Callback).cast(),
        ..Default::default()
    };
    if t.link && fs::symlink_metadata(&t.src)?.file_type().is_symlink() {
        let target = fs::read_link(&t.src)?;
        if t.is_dir {
            std::os::windows::fs::symlink_dir(target, &tmp)?
        } else {
            std::os::windows::fs::symlink_file(target, &tmp)?
        }
    } else if t.is_dir {
        link_copy(&t.src, &tmp)?
    } else {
        let result = unsafe { CopyFile2(&wide(&t.src)?, &wide(&tmp)?, Some(&params)) };
        if let Err(e) = result {
            if !matches!(e.code().0 & 0xffff, 80 | 183) {
                let _ = dispose(&tmp, false);
            }
            return Err(e.into());
        }
    }
    let committed = (|| {
        if !j.active() {
            return Err(Error::Denied);
        }
        if direct {
            return Ok(());
        }
        if !t.link && fs::metadata(&tmp)?.len() != t.size {
            return Err(Error::Other("The copy is incomplete.".into()));
        }
        rename(&tmp, &t.dst, t.replace)
    })();
    if committed.is_err() {
        let _ = dispose(&tmp, t.is_dir);
    }
    committed.map(|()| held)
}
/// Takes down what became of something. `all` is false for a move that left the original behind,
/// which must not be undone by moving the copy over it.
fn completed(t: Task, j: &Job, all: bool) {
    let mut r = lock(&j.report);
    if !t.is_dir {
        r.bytes += t.size;
        r.files += 1
    }
    if !all && !t.replace {
        return;
    }
    if t.replace {
        r.replaced += 1
    } else if t.merged {
        r.merged.push((plain(&t.src), plain(&t.dst)))
    } else if t.top {
        r.done.push((plain(&t.src), plain(&t.dst)))
    }
}
fn allowed(p: &Path) -> Result<(), Error> {
    if p.components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
        || p.file_name().is_none()
    {
        return Err(Error::BadName);
    }
    if let Some(s) = p.file_name().and_then(|v| v.to_str()) {
        if name_problem(s).is_some() {
            return Err(Error::BadName);
        }
    }
    Ok(())
}
fn check_pair(a: &Path, b: &Path, moving: bool) -> Result<(), Error> {
    allowed(a)?;
    allowed(b)?;
    if moving {
        safe_root(a)?
    }
    let m = fs::symlink_metadata(a)?;
    if m.is_dir() && !surrogate(a, &m)? {
        let actual = real(a)?;
        if real(parent(b))?.ancestors().any(|v| same(v, &actual)) || same(&real(b)?, &actual) {
            return Err(Error::IntoItself);
        }
    } else if same(&real(parent(a))?, &real(parent(b))?)
        && a.file_name()
            .zip(b.file_name())
            .is_some_and(|(x, y)| same(Path::new(x), Path::new(y)))
    {
        return Err(Error::IntoItself);
    }
    Ok(())
}
struct Folder {
    src: PathBuf,
    dst: PathBuf,
    meta: Metadata,
    existing: bool,
    merged: bool,
    errors: usize,
}
fn prepare(
    src: &Path,
    dst: &Path,
    merged: bool,
    moving: bool,
    j: &Job,
) -> Result<Option<Task>, Error> {
    let m = fs::symlink_metadata(src)?;
    let is_dir = m.file_attributes() & 16 != 0;
    let link = surrogate(src, &m)?;
    let mut target = dst.to_owned();
    let mut replace = false;
    if let Ok(old) = fs::symlink_metadata(dst) {
        let old_dir = old.file_attributes() & 16 != 0;
        if !is_dir || !old_dir || link || surrogate(dst, &old)? {
            let clash = Clash {
                source: plain(src),
                dest: plain(dst),
                source_size: m.len(),
                dest_size: old.len(),
                source_modified: m.last_write_time(),
                dest_modified: old.last_write_time(),
            };
            let _guard = lock(&j.ask);
            match j.w.clash(&clash) {
                Answer::Stop => {
                    j.stop.store(true, Ordering::Relaxed);
                    return Ok(None);
                }
                Answer::Skip => {
                    lock(&j.report).skipped += 1;
                    return Ok(None);
                }
                Answer::KeepBoth => target = numbered(dst, is_dir, false),
                Answer::Replace if old_dir || is_dir => {
                    j.fail(src, Error::Denied);
                    return Ok(None);
                }
                Answer::Replace => replace = true,
            }
        }
    }
    Ok(Some(Task {
        src: src.into(),
        dst: target,
        merged,
        moving,
        replace,
        link,
        is_dir,
        size: if is_dir { 0 } else { m.len() },
        network: false,
        top: false,
    }))
}
fn on_remote(p: &Path) -> bool {
    volume(p).is_ok_and(|r| unsafe { GetDriveTypeW(&r) == 4 })
}
fn fat32(p: &Path) -> bool {
    let mut name = [0u16; 32];
    if let Ok(root) = volume(p) {
        unsafe {
            if GetVolumeInformationW(&root, None, None, None, None, Some(&mut name)).is_ok() {
                return String::from_utf16_lossy(&name).starts_with("FAT32");
            }
        }
    }
    false
}
fn transfer(pairs: &[(PathBuf, PathBuf)], moving: bool, w: &dyn Watcher) -> Report {
    run(pairs, moving, false, w)
}
/// With `apart`, everything is treated as if it went to another drive.
fn run(pairs: &[(PathBuf, PathBuf)], moving: bool, apart: bool, w: &dyn Watcher) -> Report {
    let j = Job::new(w);
    for (src, dst) in pairs {
        if let Err(e) = check_pair(src, dst, moving) {
            j.fail(src, e)
        }
    }
    if !lock(&j.report).failed.is_empty() {
        return j.finish();
    }
    for (source, dest) in pairs {
        if !j.active() {
            break;
        }
        let dir = parent(dest);
        if let Err(e) = fs::create_dir_all(dir) {
            j.fail(source, e.into());
            continue;
        }
        let workers = threads(source).min(threads(dir));
        let network = on_remote(source) || on_remote(dir);
        let fat = fat32(dir);
        let mut folders = vec![];
        let initial = {
            let r = lock(&j.report);
            (r.failed.len(), r.skipped)
        };
        lock(&j.state).0.counting = true;
        if !moving && source.is_file() {
            let mut free = 0u64;
            if let Ok(path) = wide(dir) {
                if unsafe { GetDiskFreeSpaceExW(&path, Some(&mut free), None, None) }.is_ok()
                    && fs::symlink_metadata(source).is_ok_and(|m| m.len() > free)
                {
                    j.fail(source, Error::DiskFull);
                    continue;
                }
            }
        }
        let mut scheduled = HashSet::new();
        {
            let (tx, rx) = sync_channel::<Task>(workers * 8);
            let rx = Mutex::new(rx);
            // Each worker owns its temporary file. Collision decisions stay on the walker.
            thread::scope(|workers_scope| {
                for _ in 0..workers {
                    workers_scope.spawn(|| {
                        let mut batch = Batch::default();
                        loop {
                            let Ok(t) = lock(&rx).recv() else { break };
                            while j.active() {
                                match copy_file(&t, &j) {
                                    Ok(held) => {
                                        j.progress(&t.src, 0, 1);
                                        match held {
                                            Some(f) => batch.add(t, f, &j),
                                            None => completed(t, &j, true),
                                        }
                                        break;
                                    }
                                    Err(e) => {
                                        if !j.retry(&t.src, e) {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        // Also when it was stopped: these are copied, so their move gets finished.
                        batch.finish(&j)
                    });
                }
                let mut stack = vec![(source.clone(), dest.clone(), false)];
                while let Some((src, dst, merged)) = stack.pop() {
                    if !j.active() {
                        break;
                    }
                    let mut t = match prepare(&src, &dst, merged, moving, &j) {
                        Ok(Some(t)) => t,
                        Ok(None) => continue,
                        Err(e) => {
                            if j.retry(&src, e) {
                                stack.push((src, dst, merged))
                            }
                            continue;
                        }
                    };
                    t.top = src == *source;
                    let existing = fs::symlink_metadata(&t.dst).is_ok();
                    if moving && !apart && (!existing || t.replace) {
                        let res = wide(&src).and_then(|a| wide(&t.dst).map(|b| (a, b)));
                        if let Ok((a, b)) = res {
                            match unsafe {
                                MoveFileExW(
                                    &a,
                                    &b,
                                    if t.replace {
                                        MOVEFILE_REPLACE_EXISTING
                                    } else {
                                        MOVE_FILE_FLAGS(0)
                                    },
                                )
                            } {
                                Ok(()) => {
                                    j.count(t.size);
                                    j.progress(&src, t.size, 1);
                                    completed(t, &j, true);
                                    continue;
                                }
                                Err(e) if e.code().0 & 0xffff == 17 => {}
                                Err(e) => {
                                    if j.retry(&src, e.into()) {
                                        stack.push((src, dst, merged))
                                    }
                                    continue;
                                }
                            }
                        }
                    }
                    if t.is_dir && !t.link {
                        if !existing {
                            if let Err(e) = fs::create_dir(&t.dst) {
                                if j.retry(&src, e.into()) {
                                    stack.push((src, dst, merged))
                                }
                                continue;
                            }
                        }
                        let meta = match fs::symlink_metadata(&src) {
                            Ok(m) => m,
                            Err(e) => {
                                j.fail(&src, e.into());
                                continue;
                            }
                        };
                        if surrogate(&src, &meta).unwrap_or(true)
                            || fs::symlink_metadata(&t.dst)
                                .map_or(true, |m| surrogate(&t.dst, &m).unwrap_or(true))
                        {
                            j.fail(&src, Error::Denied);
                            continue;
                        }
                        folders.push(Folder {
                            src: src.clone(),
                            dst: t.dst.clone(),
                            meta,
                            existing,
                            merged,
                            errors: initial.0,
                        });
                        match fs::read_dir(&src) {
                            Ok(entries) => {
                                for entry in entries {
                                    if !j.active() {
                                        break;
                                    }
                                    match entry {
                                        Ok(v) => stack.push((
                                            v.path(),
                                            t.dst.join(v.file_name()),
                                            existing,
                                        )),
                                        Err(e) => j.fail(&src, e.into()),
                                    }
                                }
                            }
                            Err(e) => j.fail(&src, e.into()),
                        }
                    } else {
                        if fat && t.size > u32::MAX as u64 {
                            j.fail(&src, Error::TooBig);
                            continue;
                        }
                        if !scheduled.insert(t.dst.clone()) {
                            j.fail(&src, Error::BadName);
                            continue;
                        }
                        t.network = network;
                        j.count(t.size);
                        if tx.send(t).is_err() {
                            break;
                        }
                    }
                }
                drop(tx);
                lock(&j.state).0.counting = false;
            });
        }
        for folder in folders.into_iter().rev() {
            let r = lock(&j.report);
            let incomplete = r.failed.len() != folder.errors
                || r.skipped != initial.1
                || r.stopped
                || j.stop.load(Ordering::Relaxed);
            drop(r);
            if !folder.existing {
                if let Err(e) = folder_info(&folder) {
                    j.fail(&folder.dst, e)
                }
            }
            // Only works on empty ones, so everything that is still in there stays.
            let gone = !moving
                || match dispose(&folder.src, true) {
                    Ok(()) => true,
                    Err(e) => {
                        if !incomplete {
                            j.fail(&folder.src, e)
                        }
                        false
                    }
                };
            if folder.existing {
                continue;
            }
            let mut r = lock(&j.report);
            if gone {
                let pair = (plain(&folder.src), plain(&folder.dst));
                if folder.src == *source {
                    r.done.push(pair)
                } else if folder.merged {
                    r.merged.push(pair)
                }
                continue;
            }
            // The move ended halfway. These are the parts that did get there, each as a whole.
            for e in fs::read_dir(&folder.dst).into_iter().flatten().flatten() {
                let from = folder.src.join(e.file_name());
                if matches!(fs::symlink_metadata(&from), Err(e) if e.kind() == io::ErrorKind::NotFound) {
                    r.merged.push((plain(&from), plain(&e.path())))
                }
            }
        }
    }
    j.finish()
}
fn folder_info(f: &Folder) -> Result<(), Error> {
    let h = open_link(&f.dst, 0x100)?;
    let times = fs::FileTimes::new()
        .set_modified(f.meta.modified()?)
        .set_accessed(f.meta.accessed()?);
    h.set_times(times)?;
    unsafe {
        SetFileAttributesW(
            &wide(&f.dst)?,
            FILE_FLAGS_AND_ATTRIBUTES(match f.meta.file_attributes() & 0x3127 {
                0 => 128,
                bits => bits,
            }),
        )?
    }
    Ok(())
}
pub fn copy_to(pairs: &[(PathBuf, PathBuf)], w: &dyn Watcher) -> Report {
    transfer(pairs, false, w)
}
pub fn move_to(pairs: &[(PathBuf, PathBuf)], w: &dyn Watcher) -> Report {
    transfer(pairs, true, w)
}
fn into(sources: &[PathBuf], dest: &Path, moving: bool, w: &dyn Watcher) -> Report {
    let mut pairs = vec![];
    for source in sources {
        let Some(name) = source.file_name() else {
            return Report {
                failed: vec![(plain(source), Error::Denied)],
                ..Default::default()
            };
        };
        let mut dst = dest.join(name);
        if real(dest)
            .ok()
            .zip(real(parent(source)).ok())
            .is_some_and(|(a, b)| same(&a, &b))
        {
            if moving {
                continue;
            }
            dst = numbered(&dst, source.is_dir(), true)
        }
        pairs.push((source.clone(), dst))
    }
    transfer(&pairs, moving, w)
}
pub fn copy(sources: &[PathBuf], dest: &Path, w: &dyn Watcher) -> Report {
    into(sources, dest, false, w)
}
pub fn move_into(sources: &[PathBuf], dest: &Path, w: &dyn Watcher) -> Report {
    into(sources, dest, true, w)
}
pub fn erase(paths: &[PathBuf], w: &dyn Watcher) -> Report {
    let j = Job::new(w);
    for root in paths {
        if !j.active() {
            break;
        }
        if let Err(e) = safe_root(root) {
            j.fail(root, e);
            continue;
        }
        let mut folders = vec![];
        let mut stack = vec![root.clone()];
        let n = threads(root);
        let (tx, rx) = sync_channel::<(PathBuf, bool, u64)>(n * 8);
        let rx = Mutex::new(rx);
        thread::scope(|scope| {
            for _ in 0..n {
                scope.spawn(|| loop {
                    let Ok((p, dir, size)) = lock(&rx).recv() else {
                        break;
                    };
                    while j.active() {
                        match dispose(&p, dir) {
                            Ok(()) => {
                                j.progress(&p, size, 1);
                                let mut r = lock(&j.report);
                                r.files += 1;
                                r.bytes += size;
                                break;
                            }
                            Err(e) => {
                                if !j.retry(&p, e) {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
            while let Some(p) = stack.pop() {
                if !j.active() {
                    break;
                }
                let result = (|| -> Result<(), Error> {
                    let m = fs::symlink_metadata(&p)?;
                    let dir = m.file_attributes() & 16 != 0;
                    if dir && !surrogate(&p, &m)? {
                        let entries = fs::read_dir(&p)?;
                        folders.push(p.clone());
                        for entry in entries {
                            if !j.active() {
                                break;
                            }
                            stack.push(entry?.path())
                        }
                    } else {
                        j.count(m.len());
                        let _ = tx.send((p.clone(), dir, m.len()));
                    }
                    Ok(())
                })();
                if let Err(e) = result {
                    if j.retry(&p, e) {
                        stack.push(p)
                    }
                }
            }
            drop(tx);
            lock(&j.state).0.counting = false;
        });
        for p in folders.into_iter().rev() {
            while j.active() {
                match dispose(&p, true) {
                    Ok(()) => break,
                    Err(e) => {
                        if !j.retry(&p, e) {
                            break;
                        }
                    }
                }
            }
        }
    }
    j.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, os::windows::process::CommandExt, process::Command};
    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            let path = unique(&std::env::temp_dir()).unwrap();
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    struct Watch(Answer);
    impl Watcher for Watch {
        fn go_on(&self) -> bool {
            true
        }
        fn progress(&self, _: Progress, _: &Path) {}
        fn trouble(&self, _: &Path, _: &Error) -> Retry {
            Retry::Skip
        }
        fn clash(&self, _: &Clash) -> Answer {
            self.0
        }
    }
    const W: Watch = Watch(Answer::KeepBoth);

    /// Does something once, in the middle of copying a file.
    struct Meddler<F: Fn() -> bool + Sync>(AtomicBool, F);
    impl<F: Fn() -> bool + Sync> Watcher for Meddler<F> {
        fn go_on(&self) -> bool {
            true
        }
        fn progress(&self, _: Progress, _: &Path) {
            if !self.0.load(Ordering::Relaxed) && (self.1)() {
                self.0.store(true, Ordering::Relaxed)
            }
        }
        fn trouble(&self, _: &Path, _: &Error) -> Retry {
            Retry::Skip
        }
        fn clash(&self, _: &Clash) -> Answer {
            Answer::KeepBoth
        }
    }

    /// Every file below a folder with what is in it.
    fn all(root: &Path) -> std::collections::BTreeMap<String, String> {
        let mut out = std::collections::BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                let name = e.path().strip_prefix(root).unwrap().to_string_lossy().into_owned();
                if e.path().is_dir() {
                    out.insert(name, "/".into());
                    stack.push(e.path())
                } else {
                    out.insert(name, String::from_utf8_lossy(&fs::read(e.path()).unwrap()).chars().take(20).collect());
                }
            }
        }
        out
    }

    #[test]
    fn moving_to_another_drive() {
        let d = Tmp::new();
        let (a, b) = (d.0.join("a"), d.0.join("b"));
        fs::create_dir_all(a.join("x/empty")).unwrap();
        fs::write(a.join("x/one.txt"), "one").unwrap();
        fs::write(a.join("x/one.txt:stream"), "more").unwrap();
        fs::write(a.join("large.bin"), vec![b'x'; 9 << 20]).unwrap();
        let locked = a.join("x/read only.txt");
        fs::write(&locked, "two").unwrap();
        unsafe { SetFileAttributesW(&wide(&locked).unwrap(), FILE_FLAGS_AND_ATTRIBUTES(1)).unwrap() }
        let before = all(&a);

        let r = run(&[(a.clone(), b.clone())], true, true, &W);
        assert!(r.failed.is_empty() && !r.stopped, "{r:?}");
        assert_eq!((r.files, r.done.len(), r.merged.len()), (3, 1, 0));
        assert!(!a.exists());
        assert_eq!(all(&b), before);
        assert_eq!(fs::read(b.join("x/one.txt:stream")).unwrap(), b"more");
        assert_eq!(b.join("x/read only.txt").metadata().unwrap().file_attributes() & 1, 1);

        // A single file, over one that is there already.
        let (from, to) = (d.0.join("from.txt"), d.0.join("to.txt"));
        fs::write(&from, "new").unwrap();
        fs::write(&to, "old").unwrap();
        let r = run(&[(from.clone(), to.clone())], true, true, &Watch(Answer::Replace));
        assert_eq!((r.replaced, r.done.len()), (1, 0), "{r:?}");
        assert!(!from.exists());
        assert_eq!(fs::read(&to).unwrap(), b"new");
    }

    #[test]
    fn a_file_saved_while_moving_is_kept() {
        let d = Tmp::new();
        let (a, b) = (d.0.join("a.bin"), d.0.join("b.bin"));
        fs::write(&a, vec![b'o'; 40 << 20]).unwrap();
        let old = d.0.join("a.old");
        // The way most programs save: the new file takes the place of the old one.
        let w = Meddler(AtomicBool::new(false), || fs::rename(&a, &old).is_ok() && fs::write(&a, "newer").is_ok());
        let r = run(&[(a.clone(), b.clone())], true, true, &w);
        assert!(w.0.load(Ordering::Relaxed), "nothing was tried: {r:?}");
        assert_eq!(fs::read(&a).unwrap(), b"newer");
        assert_eq!(fs::metadata(&b).unwrap().len(), 40 << 20);
        assert!(!old.exists(), "this is the one that was moved");
        // And nobody can write into the one that is being copied.
        let c = d.0.join("c.bin");
        let w = Meddler(AtomicBool::new(false), || {
            assert!(File::options().append(true).open(&b).is_err());
            true
        });
        let r = run(&[(b.clone(), c.clone())], true, true, &w);
        assert!(r.failed.is_empty() && w.0.load(Ordering::Relaxed) && !b.exists(), "{r:?}");
    }

    #[test]
    fn what_cannot_leave_is_not_copied() {
        let d = Tmp::new();
        let (a, b) = (d.0.join("a.txt"), d.0.join("b.txt"));
        fs::write(&a, "one").unwrap();
        // Open in a program that doesn't let anybody delete it.
        let open = File::options().read(true).share_mode(1).open(&a).unwrap();
        let r = run(&[(a.clone(), b.clone())], true, true, &W);
        assert_eq!((r.failed.len(), r.done.len()), (1, 0), "{r:?}");
        assert_eq!(r.failed[0].1, Error::InUse);
        assert!(!b.exists());
        drop(open);
        assert_eq!(fs::read(&a).unwrap(), b"one");
    }

    #[test]
    fn drives() {
        let d = Tmp::new();
        fs::create_dir(d.0.join("to")).unwrap();
        assert!(same_drive(&d.0.join("a.txt"), &d.0.join("to")));
        let free = (b'A'..=b'Z').map(|c| format!("{}:\\", c as char)).find(|r| !Path::new(r).exists());
        assert!(free.is_none_or(|r| !same_drive(&d.0.join("a.txt"), Path::new(&r))));
    }

    /// Stops after some files.
    struct Few(std::sync::atomic::AtomicI32);
    impl Watcher for Few {
        fn go_on(&self) -> bool {
            self.0.fetch_sub(1, Ordering::Relaxed) > 0
        }
        fn progress(&self, _: Progress, _: &Path) {}
        fn trouble(&self, _: &Path, _: &Error) -> Retry {
            Retry::Skip
        }
        fn clash(&self, _: &Clash) -> Answer {
            Answer::Stop
        }
    }

    #[test]
    fn a_stopped_move_can_be_undone() {
        let d = Tmp::new();
        let (a, b) = (d.0.join("a"), d.0.join("b"));
        for i in 0..6 {
            fs::create_dir_all(a.join(format!("{i}/in"))).unwrap();
            for k in 0..8 {
                fs::write(a.join(format!("{i}/{k}.txt")), format!("{i} {k}")).unwrap();
                fs::write(a.join(format!("{i}/in/{k}.txt")), format!("{i} in {k}")).unwrap();
            }
        }
        let before = all(&a);
        let mut halfway = 0;
        for steps in [40, 150, 260, 400] {
            let r = run(&[(a.clone(), b.clone())], true, true, &Few(steps.into()));
            let (left, there) = (all(&a), all(&b));
            if r.stopped {
                halfway += (!there.is_empty() && !left.is_empty()) as u32;
                assert!(r.done.is_empty());
            }
            // Every file is in exactly one of the two places.
            let files = |m: &std::collections::BTreeMap<String, String>| m.iter().filter(|(_, v)| *v != "/").map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>();
            let mut both = files(&left);
            both.extend(files(&there));
            both.sort();
            assert_eq!(both, files(&before), "after {steps}");
            // Going back along what was taken down brings everything home.
            let back: Vec<_> = r.done.iter().chain(&r.merged).map(|(x, y)| (y.clone(), x.clone())).collect();
            let r = move_to(&back, &W);
            assert!(r.failed.is_empty(), "{r:?}");
            assert_eq!(all(&a), before, "after {steps}");
            let _ = fs::remove_dir_all(&b);
        }
        assert!(halfway > 0, "never stopped in the middle");
    }

    #[test]
    fn one_bad_file_does_not_hide_the_rest() {
        let d = Tmp::new();
        let (a, b) = (d.0.join("a"), d.0.join("b"));
        fs::create_dir_all(a.join("x")).unwrap();
        fs::write(a.join("x/good.txt"), "good").unwrap();
        fs::write(a.join("bad.txt"), "bad").unwrap();
        fs::write(a.join("fine.txt"), "fine").unwrap();
        let open = File::options().read(true).write(true).share_mode(0).open(a.join("bad.txt")).unwrap();
        let r = copy_to(&[(a.clone(), b.clone())], &W);
        assert_eq!((r.failed.len(), r.done.len()), (1, 1), "a copy with a hole can still be undone: {r:?}");
        fs::remove_dir_all(&b).unwrap();
        let r = run(&[(a.clone(), b.clone())], true, true, &W);
        assert_eq!(r.failed.len(), 1);
        let mut moved: Vec<_> = r.merged.iter().map(|m| m.1.strip_prefix(&b).unwrap().to_string_lossy().into_owned()).collect();
        moved.sort();
        assert_eq!(moved, ["fine.txt", "x"], "each part as a whole");
        assert!(!a.join("x").exists() && a.join("bad.txt").exists());
        drop(open);
    }

    #[test]
    #[ignore]
    fn speed_of_moving_apart() {
        let d = Tmp::new();
        for (count, len) in [(1000usize, 4096usize), (4, 64 << 20)] {
            let (a, b) = (d.0.join(format!("a{count}")), d.0.join(format!("b{count}")));
            fs::create_dir(&a).unwrap();
            for i in 0..count {
                fs::write(a.join(format!("{i}.bin")), vec![7; len]).unwrap()
            }
            let copies = d.0.join("copies");
            let start = Instant::now();
            copy_to(&[(a.clone(), copies.clone())], &W);
            let copied = start.elapsed();
            let start = Instant::now();
            let r = run(&[(a, b)], true, true, &W);
            assert!(r.failed.is_empty());
            println!("speed: {count} files of {len}: copied in {copied:?}, moved in {:?}", start.elapsed());
            fs::remove_dir_all(&copies).unwrap()
        }
    }
    #[test]
    fn tree() {
        let d = Tmp::new();
        let a = d.0.join("tree");
        let b = d.0.join("out");
        let folder = a.join("ñ".repeat(140)).join("文".repeat(150));
        fs::create_dir_all(folder.join("empty")).unwrap();
        let file = folder.join("a.txt");
        fs::write(&file, b"abc").unwrap();
        let ads = file.with_file_name("a.txt:stream");
        fs::write(&ads, b"extra").unwrap();
        unsafe { SetFileAttributesW(&wide(&file).unwrap(), FILE_FLAGS_AND_ATTRIBUTES(3)).unwrap() }
        let r = copy(std::slice::from_ref(&a), &b, &W);
        assert!(r.failed.is_empty(), "{r:?}");
        assert_eq!(r.done.len(), 1);
        assert_eq!(r.files, 1);
        let result = b.join(file.strip_prefix(&d.0).unwrap());
        assert_eq!(fs::read(&result).unwrap(), b"abc");
        assert_eq!(result.metadata().unwrap().file_attributes() & 3, 3);
        assert_eq!(
            fs::read(result.with_file_name("a.txt:stream")).unwrap(),
            b"extra"
        );
        assert!(parent(&result).join("empty").is_dir());
        let looped = copy(std::slice::from_ref(&a), &folder, &W);
        assert_eq!(looped.failed[0].1, Error::IntoItself);
        let erased = erase(&[a, b], &W);
        assert!(erased.failed.is_empty(), "{erased:?}")
    }
    #[test]
    fn clashes() {
        let d = Tmp::new();
        let file = d.0.join("a.txt");
        fs::write(&file, b"first").unwrap();
        let r = copy(std::slice::from_ref(&file), &d.0, &W);
        assert_eq!(r.done[0].1, d.0.join("a - Copy.txt"));
        let folder = d.0.join("target");
        fs::create_dir(&folder).unwrap();
        let target = folder.join("a.txt");
        fs::write(&target, b"old").unwrap();
        for ans in [
            Answer::Skip,
            Answer::KeepBoth,
            Answer::Stop,
            Answer::Replace,
        ] {
            let r = copy(std::slice::from_ref(&file), &folder, &Watch(ans));
            assert!(r.failed.is_empty(), "{r:?}");
            assert_eq!(r.stopped, ans == Answer::Stop);
            assert_eq!(r.replaced, u64::from(ans == Answer::Replace));
            assert_eq!(
                fs::read(&target).unwrap(),
                if ans == Answer::Replace {
                    b"first".as_slice()
                } else {
                    b"old".as_slice()
                }
            )
        }
        assert!(folder.join("a (2).txt").exists());
        let dir = d.0.join("inside");
        fs::create_dir(&dir).unwrap();
        fs::create_dir(folder.join("inside")).unwrap();
        fs::write(dir.join("one"), b"one").unwrap();
        let r = copy(std::slice::from_ref(&dir), &folder, &W);
        assert!(r.done.is_empty());
        assert_eq!(r.merged.len(), 1);
        let r = move_into(std::slice::from_ref(&dir), &folder, &W);
        assert_eq!(r.merged.len(), 1);
        assert!(!dir.exists());
        assert!(folder.join("inside/one (2)").exists())
    }
    #[test]
    fn swaps_and_rollback() {
        let d = Tmp::new();
        let a = d.0.join("a");
        let b = d.0.join("b");
        let c = d.0.join("c");
        fs::write(&a, "x").unwrap();
        fs::write(&b, "y").unwrap();
        rename_all(&[(a.clone(), b.clone()), (b.clone(), a.clone())]).unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"y");
        assert!(rename_all(&[(a.clone(), b.clone())]).is_err());
        let locked = File::options().read(true).share_mode(1).open(&b).unwrap();
        assert!(rename_all(&[(a.clone(), c.clone()), (b.clone(), d.0.join("d"))]).is_err());
        drop(locked);
        assert_eq!(fs::read(&a).unwrap(), b"y");
        assert!(!c.exists());
        // Stopping halfway leaves everything as it was, also when names trade places.
        let swap = [(a.clone(), b.clone()), (b.clone(), a.clone())];
        let before = (fs::read(&a).unwrap(), fs::read(&b).unwrap());
        let mut steps = vec![];
        rename_all_with(&swap, &mut |n, of| {
            steps.push((n, of));
            true
        })
        .unwrap();
        assert_eq!(steps, [(0, 4)]);
        assert_eq!((fs::read(&b).unwrap(), fs::read(&a).unwrap()), before);
        rename_all(&swap).unwrap();
        let many: Vec<_> = (0..70).map(|i| (d.0.join(format!("m{i}")), d.0.join(format!("m{}", i + 1)))).collect();
        many.iter().for_each(|m| fs::write(&m.0, m.0.to_string_lossy().as_bytes()).unwrap());
        let stopped = rename_all_with(&many, &mut |n, _| n < 96);
        assert!(matches!(stopped, Err((_, Error::Stopped))));
        for (from, _) in &many {
            assert_eq!(fs::read(from).unwrap(), from.to_string_lossy().as_bytes());
        }
        assert!(fs::read_dir(&d.0).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".op-")));
        rename_all(&many).unwrap();
        assert_eq!(fs::read(d.0.join("m70")).unwrap(), d.0.join("m69").to_string_lossy().as_bytes());
        rename_all(&[(a.clone(), d.0.join("A"))]).unwrap();
        assert!(fs::read_dir(&d.0)
            .unwrap()
            .flatten()
            .any(|e| e.file_name() == "A"));
    }
    #[test]
    fn twins() {
        let d = Tmp::new();
        let a = d.0.join("a");
        let mut data = vec![1; 200000];
        fs::write(&a, &data).unwrap();
        fs::hard_link(&a, d.0.join("same")).unwrap();
        fs::write(d.0.join("copy"), &data).unwrap();
        data[40000] = 0;
        fs::write(d.0.join("different"), data).unwrap();
        let mut matches = vec![];
        twins::find(&d.0, 0, &AtomicBool::new(false), &|_, _| {}, &mut |s| {
            matches.push(s)
        });
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].files.len(), 2)
    }
    #[test]
    fn cancel() {
        struct Stop(AtomicBool);
        impl Watcher for Stop {
            fn progress(&self, p: Progress, _: &Path) {
                if p.bytes > 0 {
                    self.0.store(true, Ordering::Relaxed)
                }
            }
            fn go_on(&self) -> bool {
                !self.0.load(Ordering::Relaxed)
            }
            fn clash(&self, _: &Clash) -> Answer {
                Answer::Replace
            }
            fn trouble(&self, _: &Path, _: &Error) -> Retry {
                Retry::Stop
            }
        }
        let d = Tmp::new();
        let source = d.0.join("big");
        let out = d.0.join("out");
        File::create(&source).unwrap().set_len(32 << 20).unwrap();
        fs::create_dir(&out).unwrap();
        fs::write(out.join("big"), b"old").unwrap();
        let r = copy(&[source], &out, &Stop(AtomicBool::new(false)));
        assert!(r.stopped);
        assert_eq!(fs::read(out.join("big")).unwrap(), b"old");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    }
    #[test]
    fn junction() {
        let d = Tmp::new();
        let source = d.0.join("folder");
        let outside = d.0.join("outside");
        let out = d.0.join("out");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&outside).unwrap();
        let keep = outside.join("keep");
        fs::write(&keep, "keep").unwrap();
        let junction = source.join("junction");
        let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        assert!(Command::new(powershell).creation_flags(0x08000000).args(["-NoProfile","-NonInteractive","-Command","$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:TEST_LINK -Target $env:TEST_TARGET | Out-Null"]).env("TEST_LINK",&junction).env("TEST_TARGET",&outside).status().unwrap().success());
        let linked = std::os::windows::fs::symlink_file(&keep, source.join("file-link")).is_ok();
        let report = copy(std::slice::from_ref(&source), &out, &W);
        assert!(report.failed.is_empty(), "{report:?}");
        let copied = out.join("folder/junction");
        assert!(surrogate(&copied, &fs::symlink_metadata(&copied).unwrap()).unwrap());
        if linked {
            assert!(out.join("folder/file-link").is_symlink())
        }
        assert_eq!(
            copy(std::slice::from_ref(&outside), &junction, &W).failed[0].1,
            Error::IntoItself
        );
        let report = erase(&[source, out], &W);
        assert!(report.failed.is_empty(), "{report:?}");
        assert_eq!(fs::read(keep).unwrap(), b"keep")
    }
    #[test]
    #[ignore]
    fn recycle() {
        let d = Tmp::new();
        let p = d.0.join("example.txt");
        fs::write(&p, "fixture").unwrap();
        let (a, failed) = bin::put(std::slice::from_ref(&p));
        assert!(failed.is_empty(), "{failed:?}");
        assert!(!p.exists());
        assert_eq!(a.len(), 1);
        assert!(bin::list().contains(&a[0]));
        let restored = bin::restore(&a, &W);
        assert_eq!(restored[0].1.as_ref().unwrap(), &p);
        assert_eq!(fs::read(&p).unwrap(), b"fixture");
        let (b, _) = bin::put(&[p]);
        assert!(bin::purge(&b, &W).is_empty());
        assert!(!b[0].stored.exists())
    }
    #[test]
    #[ignore]
    fn speed() {
        let d = Tmp::new();
        let mut free = 0;
        unsafe { GetDiskFreeSpaceExW(&wide(&d.0).unwrap(), Some(&mut free), None, None).unwrap() };
        assert!(free > 9 << 30);
        for (name, count, len) in [("small", 4000usize, 4096usize), ("large", 1, 1 << 30)] {
            let source = d.0.join(name);
            fs::create_dir(&source).unwrap();
            let data = vec![42; len.min(1 << 20)];
            for i in 0..count {
                let mut f = File::create(source.join(format!("{i}.bin"))).unwrap();
                for _ in 0..len / data.len() {
                    f.write_all(&data).unwrap()
                }
                // Otherwise the first copy also pays for writing the source to disk.
                if count == 1 {
                    f.sync_all().unwrap()
                }
            }
            thread::sleep(Duration::from_secs(1));
            let robo = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32/robocopy.exe");
            // Taking turns, so that neither always runs on a colder cache.
            for round in 0..3 {
                let ours = d.0.join(format!("copy-{name}-{round}"));
                let theirs = d.0.join(format!("robo-{name}-{round}"));
                let start = Instant::now();
                let r = copy(std::slice::from_ref(&source), &ours, &W);
                let time = start.elapsed();
                assert!(r.failed.is_empty(), "{r:?}");
                assert_eq!(r.files, count as u64);
                fs::remove_dir_all(&ours).unwrap();
                let start = Instant::now();
                let status = Command::new(&robo)
                    .creation_flags(0x08000000)
                    .arg(&source)
                    .arg(&theirs)
                    .args(["/mt", "/r:0", "/w:0", "/nfl", "/ndl", "/njh", "/njs", "/np"])
                    .output()
                    .unwrap()
                    .status;
                let robo_time = start.elapsed();
                assert!(status.code().is_some_and(|c| c < 8));
                fs::remove_dir_all(&theirs).unwrap();
                println!(
                    "{name} native {time:?} robocopy {robo_time:?} workers {}",
                    threads(&source)
                );
            }
        }
    }
}
