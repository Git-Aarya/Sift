//! A searchable list of every file on the PC.
//!
//! Each drive gets one compact file that is mapped into memory and scanned, so a search needs no
//! service in the background and almost no private memory: Windows keeps the pages while they are
//! useful and drops them when something else needs the room.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub mod query;
pub use query::Query;

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Where index files are kept.
    pub dir: PathBuf,
    /// Drive roots to cover, such as `C:\`.
    pub drives: Vec<PathBuf>,
    /// Folders to leave out, on top of the built-in ones.
    pub skip: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub files: u64,
    pub folders: u64,
    /// Folders that had to be read again. Zero when nothing had changed.
    pub reread: u64,
    pub rebuilt: bool,
}

/// One file or folder in the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Id {
    pub drive: u8,
    pub at: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub id: Id,
    /// Higher is better.
    pub score: i32,
}

#[derive(Debug, Clone, Default)]
pub struct Found {
    /// Best first.
    pub hits: Vec<Hit>,
    /// How many matched, including those beyond the limit.
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub path: PathBuf,
    /// For a folder: everything in it.
    pub size: u64,
    /// Files in a folder, at any depth. 1 for a file.
    pub files: u64,
    /// FILETIME ticks, UTC.
    pub modified: u64,
    pub attrs: u32,
}

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    sync::atomic::Ordering,
};
use windows::Win32::{
    Foundation::HANDLE,
    System::{Ioctl::*, IO::DeviceIoControl},
};
fn handle(f: &File) -> HANDLE {
    HANDLE(f.as_raw_handle())
}
struct Journal {
    file: File,
    data: USN_JOURNAL_DATA_V0,
}
impl Journal {
    fn open(root: &Path) -> Option<Self> {
        let root = root.ancestors().last()?;
        let file = File::options()
            .access_mode(0x80)
            .custom_flags(0x02000000)
            .open(root)
            .ok()?;
        let mut data = USN_JOURNAL_DATA_V0::default();
        let mut n = 0;
        unsafe {
            DeviceIoControl(
                handle(&file),
                FSCTL_QUERY_USN_JOURNAL,
                None,
                0,
                Some((&mut data as *mut USN_JOURNAL_DATA_V0).cast()),
                size_of_val(&data) as u32,
                Some(&mut n),
                None,
            )
            .ok()?
        }
        Some(Self { file, data })
    }
    fn changes(
        &self,
        start: i64,
        cancel: &AtomicBool,
        mut visit: impl FnMut(u64, u64, u32),
    ) -> Option<()> {
        let mut req = READ_USN_JOURNAL_DATA_V1 {
            StartUsn: start,
            ReasonMask: u32::MAX,
            UsnJournalID: self.data.UsnJournalID,
            MinMajorVersion: 2,
            MaxMajorVersion: 3,
            ..Default::default()
        };
        let mut buf = vec![0u8; 256 << 10];
        while req.StartUsn < self.data.NextUsn {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let mut n = 0;
            unsafe {
                DeviceIoControl(
                    handle(&self.file),
                    (9 << 16) | (234 << 2) | 3,
                    Some((&req as *const READ_USN_JOURNAL_DATA_V1).cast()),
                    size_of_val(&req) as u32,
                    Some(buf.as_mut_ptr().cast()),
                    buf.len() as u32,
                    Some(&mut n),
                    None,
                )
                .ok()?
            }
            let data = buf.get(..n as usize)?;
            let next = i64::from_le_bytes(data.get(..8)?.try_into().ok()?);
            if next <= req.StartUsn {
                return None;
            }
            let mut rest = &data[8..];
            while !rest.is_empty() {
                let len = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
                let row = rest.get(..len)?;
                let ver = u16::from_le_bytes(row.get(4..6)?.try_into().ok()?);
                let at = match ver {
                    2 => 16,
                    3 => 24,
                    _ => return None,
                };
                let read = |i| Some(u64::from_le_bytes(row.get(i..i + 8)?.try_into().ok()?));
                let reason = if ver == 2 { 40 } else { 56 };
                visit(
                    read(8)?,
                    read(at)?,
                    u32::from_le_bytes(row.get(reason..reason + 4)?.try_into().ok()?),
                );
                rest = &rest[len..]
            }
            req.StartUsn = next;
        }
        Some(())
    }
}
#[cfg(test)]
#[test]
#[ignore]
fn journal_probe() {
    let j = Journal::open(Path::new("C:\\")).expect("journal unavailable");
    let mut count = 0;
    let mut parents = 0;
    j.changes(j.data.FirstUsn, &AtomicBool::new(false), |_, parent, _| {
        count += 1;
        if parent != 0 {
            parents += 1
        }
    })
    .expect("journal read failed");
    println!("{parents}/{count} records with parent IDs")
}

use std::{
    ffi::OsString,
    io::{BufWriter, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    sync::{
        mpsc::{channel, sync_channel},
        Mutex,
    },
    thread,
    time::SystemTime,
};
use windows::{
    core::{HSTRING, PWSTR},
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            NtOpenFile, NtQueryDirectoryFile, FILE_DIRECTORY_FILE, FILE_ID_FULL_DIR_INFORMATION,
            FILE_INFORMATION_CLASS, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
        },
    },
    Win32::{
        Foundation::{CloseHandle, UNICODE_STRING, WAIT_ABANDONED, WAIT_OBJECT_0},
        Storage::FileSystem::*,
        System::{
            Memory::*,
            Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
            IO::IO_STATUS_BLOCK,
        },
    },
};
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn cancelled() -> io::Error {
    io::Error::other("Cancelled.")
}
fn timestamp() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn hash(v: impl std::hash::Hash) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}
fn filename(root: &Path) -> String {
    format!("drive-{:016x}.idx", hash(root))
}
struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
struct Mapping {
    addr: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}
// A view is read-only and stays valid until the final reader drops it.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}
impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.addr);
        }
    }
}
impl Mapping {
    fn new(path: &Path) -> io::Result<Self> {
        let f = File::options().read(true).share_mode(1 | 4).open(path)?;
        let len = usize::try_from(f.metadata()?.len()).map_err(|_| invalid())?;
        if !(HEADER..=u32::MAX as usize).contains(&len) {
            return Err(invalid());
        }
        unsafe {
            let mapping = Owned(CreateFileMappingW(
                handle(&f),
                None,
                PAGE_READONLY,
                0,
                0,
                None,
            )?);
            let addr = MapViewOfFile(mapping.0, FILE_MAP_READ, 0, 0, len);
            if addr.Value.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { addr, len })
        }
    }
    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.addr.Value.cast(), self.len) }
    }
}
const HEADER: usize = 80;
const MAGIC: &[u8; 8] = b"FILEIDX4";
const WIDTH: usize = 41;
fn word(data: &[u8], i: usize) -> u64 {
    let mut b = [0; 8];
    b.copy_from_slice(&data[i..i + 8]);
    u64::from_le_bytes(b)
}
// Names on disk are WTF-8. OsString's Windows encoding is only reconstructed
// through checked UTF-16 so that untrusted bytes never reach an unsafe constructor.
fn os(bytes: &[u8]) -> Option<OsString> {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Some(s.into());
    }
    let mut out = vec![];
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                out.extend(s.encode_utf16());
                break;
            }
            Err(e) => {
                let n = e.valid_up_to();
                out.extend(std::str::from_utf8(&rest[..n]).ok()?.encode_utf16());
                rest = &rest[n..];
                if rest.len() < 3
                    || rest[0] != 0xed
                    || !(0xa0..=0xbf).contains(&rest[1])
                    || !(0x80..=0xbf).contains(&rest[2])
                {
                    return None;
                }
                out.push(0xd000 | ((rest[1] as u16 & 63) << 6) | (rest[2] as u16 & 63));
                rest = &rest[3..];
            }
        }
    }
    Some(OsString::from_wide(&out))
}
struct Drive {
    map: Mapping,
    n: usize,
}
impl Drive {
    fn open(path: &Path) -> io::Result<Self> {
        let map = Mapping::new(path)?;
        let data = map.bytes();
        if &data[..8] != MAGIC {
            return Err(invalid());
        }
        let n = usize::try_from(word(data, 8)).map_err(|_| invalid())?;
        if n == 0
            || n > (data.len() - HEADER) / WIDTH
            || word(data, 16) != (data.len() - HEADER - n * WIDTH) as u64
        {
            return Err(invalid());
        }
        let d = Self { map, n };
        let offsets = d.offsets();
        let parents = d.parents();
        let names = d.names();
        if offsets[0] != 0 || parents[0] != 0 {
            return Err(invalid());
        }
        for i in 0..n {
            let a = offsets[i] as usize;
            let b = offsets.get(i + 1).map_or(names.len(), |v| *v as usize);
            if b <= a + 1
                || b > names.len()
                || names[b - 1] != 0
                || b - a > 131073
                || i > 0 && parents[i] as usize >= i
            {
                return Err(invalid());
            }
            let bytes = &names[a..b - 1];
            if bytes.contains(&0)
                || i > 0
                    && (bytes == b".."
                        || bytes == b"."
                        || bytes.iter().any(|v| matches!(v, b'/' | b'\\' | b':')))
                || !bytes.is_ascii() && std::str::from_utf8(bytes).is_err() && os(bytes).is_none()
            {
                return Err(invalid());
            }
        }
        if !d.path(0).is_absolute() {
            return Err(invalid());
        }
        Ok(d)
    }
    fn meta(&self, i: usize) -> u64 {
        word(self.map.bytes(), i)
    }
    fn names(&self) -> &[u8] {
        &self.map.bytes()[HEADER + self.n * WIDTH..]
    }
    fn array<T>(&self, at: usize) -> &[T] {
        // Only u32 and u64 arrays. The header and all preceding u64 arrays are
        // 8-byte aligned. The total array length was checked before the first access.
        unsafe {
            std::slice::from_raw_parts(
                self.map.bytes().as_ptr().add(HEADER + at * self.n).cast(),
                self.n,
            )
        }
    }
    fn sizes(&self) -> &[u64] {
        self.array(0)
    }
    fn times(&self) -> &[u64] {
        self.array(8)
    }
    fn ids(&self) -> &[u64] {
        self.array(16)
    }
    fn parents(&self) -> &[u32] {
        self.array(24)
    }
    fn offsets(&self) -> &[u32] {
        self.array(28)
    }
    fn attrs(&self) -> &[u32] {
        self.array(32)
    }
    fn counts(&self) -> &[u32] {
        self.array(36)
    }
    fn name(&self, i: usize) -> &[u8] {
        let a = self.offsets()[i] as usize;
        let b = self
            .offsets()
            .get(i + 1)
            .map_or(self.names().len(), |v| *v as usize);
        &self.names()[a..b - 1]
    }
    fn path(&self, mut i: usize) -> PathBuf {
        let mut parts = vec![];
        while i > 0 {
            parts.push(i);
            i = self.parents()[i] as usize
        }
        let mut p = PathBuf::from(os(self.name(0)).unwrap_or_default());
        for i in parts.into_iter().rev() {
            if let Some(s) = os(self.name(i)) {
                p.push(s)
            }
        }
        p
    }
}
// Stream immutable columns to delete-on-close scratch files. Only the
// aggregates, parents and rank hints need random access during a build.
struct Column(BufWriter<File>);
impl Column {
    fn new(dir: &Path, i: usize) -> io::Result<Self> {
        let p = dir.join(format!(".column-{}-{i}", std::process::id()));
        Ok(Self(BufWriter::with_capacity(
            256 * 1024,
            File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .custom_flags(0x04000100)
                .open(p)?,
        )))
    }
    fn emit(mut self, w: &mut impl Write) -> io::Result<()> {
        use std::io::Seek;
        self.0.flush()?;
        let f = self.0.get_mut();
        f.rewind()?;
        io::copy(f, w)?;
        Ok(())
    }
}
struct Builder {
    names: Column,
    used: usize,
    hints: Vec<u8>,
    sizes: Vec<u64>,
    times: Column,
    ids: Column,
    parents: Vec<u32>,
    offsets: Column,
    attrs: Column,
    counts: Vec<u32>,
}
struct Row {
    name: OsString,
    size: u64,
    modified: u64,
    attrs: u32,
    id: u64,
}
impl Builder {
    fn new(dir: &Path, n: usize) -> io::Result<Self> {
        Ok(Self {
            names: Column::new(dir, 0)?,
            times: Column::new(dir, 1)?,
            ids: Column::new(dir, 2)?,
            offsets: Column::new(dir, 3)?,
            attrs: Column::new(dir, 4)?,
            used: 0,
            hints: Vec::with_capacity(n),
            sizes: Vec::with_capacity(n),
            parents: Vec::with_capacity(n),
            counts: Vec::with_capacity(n),
        })
    }
    fn add(&mut self, parent: u32, row: &Row) -> io::Result<u32> {
        let dir = row.attrs & 16 != 0;
        let index = self.parents.len() as u32;
        let name = row.name.as_encoded_bytes();
        self.offsets
            .0
            .write_all(&(self.used as u32).to_le_bytes())?;
        self.names.0.write_all(name)?;
        self.names.0.write_all(&[0])?;
        self.used += name.len() + 1;
        let prior = self.hints.get(parent as usize).copied().unwrap_or(0);
        // Where programs keep their own things. The start menu is in there too, and is what people
        // mean when they type the name of a program.
        let hidden = index != 0
            && !(dir && name.eq_ignore_ascii_case(b"start menu"))
            && (prior & 128 != 0
                || row.attrs & 6 != 0
                || dir
                    && (name.starts_with(b".")
                        || [
                            b"appdata".as_slice(),
                            b"windows",
                            b"program files",
                            b"program files (x86)",
                            b"programdata",
                            b"node_modules",
                            b"site-packages",
                            b"target",
                            b"__pycache__",
                            b"venv",
                            b"build",
                            b"dist",
                            b"obj",
                            b"onedrivetemp",
                        ]
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(name))));
        self.hints
            .push(((prior & 127) + 1).min(127) | (u8::from(hidden) << 7));
        if self.used + self.parents.len() * WIDTH > u32::MAX as usize - HEADER - WIDTH {
            return Err(invalid());
        }
        self.parents.push(parent);
        self.sizes.push(if dir { 0 } else { row.size });
        self.times.0.write_all(&row.modified.to_le_bytes())?;
        self.ids.0.write_all(&row.id.to_le_bytes())?;
        self.attrs.0.write_all(&row.attrs.to_le_bytes())?;
        self.counts.push(u32::from(!dir));
        Ok(index)
    }
    fn save(
        mut self,
        p: &Path,
        serial: u64,
        j: Option<&Journal>,
        skip: u64,
        c: &AtomicBool,
    ) -> io::Result<()> {
        for i in (1..self.parents.len()).rev() {
            let parent = self.parents[i] as usize;
            self.sizes[parent] = self.sizes[parent].saturating_add(self.sizes[i]);
            self.counts[parent] = self.counts[parent].saturating_add(self.counts[i])
        }
        let mut w = BufWriter::new(File::create_new(p)?);
        w.write_all(MAGIC)?;
        for n in [
            self.parents.len() as u64,
            self.used as u64,
            timestamp() as u64,
            serial,
            j.map_or(0, |j| j.data.UsnJournalID),
            j.map_or(0, |j| j.data.NextUsn as u64),
            skip,
            0,
            0,
        ] {
            w.write_all(&n.to_le_bytes())?
        }
        macro_rules! array {
            ($v:expr) => {{
                if c.load(Ordering::Relaxed) {
                    return Err(cancelled());
                }
                let slice = &$v[..];
                w.write_all(unsafe {
                    std::slice::from_raw_parts(slice.as_ptr().cast(), size_of_val(slice))
                })?;
            }};
        }
        array!(self.sizes);
        self.times.emit(&mut w)?;
        self.ids.emit(&mut w)?;
        array!(self.parents);
        self.offsets.emit(&mut w)?;
        self.attrs.emit(&mut w)?;
        array!(self.counts);
        array!(self.hints);
        self.names.emit(&mut w)?;
        w.flush()?;
        w.get_ref().sync_all()
    }
}
fn root_row(root: &Path) -> io::Result<(Row, u64)> {
    let f = File::options()
        .access_mode(0x80)
        .custom_flags(0x02200000)
        .open(root)?;
    let m = f.metadata()?;
    if !m.is_dir() || m.file_attributes() & 0x400 != 0 {
        return Err(invalid());
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle(&f), &mut info)? }
    Ok((
        Row {
            name: root.as_os_str().to_owned(),
            size: 0,
            modified: m.last_write_time(),
            attrs: m.file_attributes(),
            id: (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64,
        },
        info.dwVolumeSerialNumber as u64,
    ))
}
fn read(path: &Path, buf: &mut [u64], cancel: &AtomicBool) -> io::Result<Vec<Row>> {
    let mut p: Vec<u16> = path.as_os_str().encode_wide().collect();
    if p.starts_with(&[92, 92, 63, 92]) {
        p[1] = 63
    } else if p.starts_with(&[92, 92]) {
        p.splice(..2, r"\??\UNC\".encode_utf16());
    } else {
        p.splice(..0, r"\??\".encode_utf16());
    }
    let len = u16::try_from(p.len() * 2).map_err(|_| invalid())?;
    let mut name = UNICODE_STRING {
        Length: len,
        MaximumLength: len,
        Buffer: PWSTR(p.as_mut_ptr()),
    };
    let oa = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        ObjectName: &mut name,
        Attributes: windows::Win32::Foundation::OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let mut raw = HANDLE::default();
    let mut status = IO_STATUS_BLOCK::default();
    let st = unsafe {
        NtOpenFile(
            &mut raw,
            FILE_LIST_DIRECTORY.0 | 0x100000,
            &oa,
            &mut status,
            7,
            FILE_DIRECTORY_FILE.0 | FILE_SYNCHRONOUS_IO_NONALERT.0 | FILE_OPEN_REPARSE_POINT.0,
        )
    };
    if st.is_err() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let f = Owned(raw);
    let mut rows = vec![];
    let mut first = true;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let st = unsafe {
            NtQueryDirectoryFile(
                f.0,
                None,
                None,
                None,
                &mut status,
                buf.as_mut_ptr().cast(),
                size_of_val(buf) as u32,
                FILE_INFORMATION_CLASS(38),
                false,
                None,
                first,
            )
        };
        if st.0 as u32 == 0x80000006 {
            break;
        }
        if st.is_err() {
            if first {
                return fallback(path, cancel);
            }
            return Err(invalid());
        }
        first = false;
        if status.Information == 0 {
            break;
        }
        let mut offset = 0;
        loop {
            if offset + size_of::<FILE_ID_FULL_DIR_INFORMATION>() > size_of_val(buf)
                || offset % 8 != 0
            {
                return Err(invalid());
            }
            let e = unsafe {
                &*buf
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast::<FILE_ID_FULL_DIR_INFORMATION>()
            };
            let n = e.FileNameLength as usize;
            let pos = offset + std::mem::offset_of!(FILE_ID_FULL_DIR_INFORMATION, FileName);
            if pos + n > status.Information || pos + n > size_of_val(buf) || !n.is_multiple_of(2) {
                return Err(invalid());
            }
            let name = unsafe {
                std::slice::from_raw_parts(buf.as_ptr().cast::<u8>().add(pos).cast::<u16>(), n / 2)
            };
            if name != [46] && name != [46, 46] {
                rows.push(Row {
                    name: OsString::from_wide(name),
                    size: e.EndOfFile.max(0) as u64,
                    modified: e.LastWriteTime as u64,
                    attrs: e.FileAttributes,
                    id: e.FileId as u64,
                })
            }
            if e.NextEntryOffset == 0 {
                break;
            }
            offset += e.NextEntryOffset as usize;
        }
    }
    Ok(rows)
}
fn fallback(dir: &Path, c: &AtomicBool) -> io::Result<Vec<Row>> {
    let mut result = vec![];
    for v in fs::read_dir(dir)?.flatten() {
        if c.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if let Ok(m) = v.metadata() {
            result.push(Row {
                name: v.file_name(),
                size: m.len(),
                modified: m.last_write_time(),
                attrs: m.file_attributes(),
                id: 0,
            })
        }
    }
    Ok(result)
}

struct Policy {
    skip: Vec<PathBuf>,
    profile: Option<PathBuf>,
}
impl Policy {
    fn new(o: &Options) -> Self {
        let mut skip = o.skip.clone();
        skip.push(o.dir.clone());
        if let Some(dir) = std::env::var_os("SystemRoot") {
            for folder in ["WinSxS", "servicing", "SoftwareDistribution"] {
                skip.push(PathBuf::from(&dir).join(folder))
            }
        }
        Self {
            skip,
            profile: std::env::var_os("USERPROFILE").map(PathBuf::from),
        }
    }
    fn skip(&self, parent: &Path, row: &Row) -> bool {
        let name = row.name.as_encoded_bytes();
        if [
            b"$Recycle.Bin".as_slice(),
            b"System Volume Information",
            b"$WinREAgent",
            b"Windows.old",
        ]
        .iter()
        .any(|s| name.eq_ignore_ascii_case(s))
        {
            return true;
        }
        self.skip.iter().any(|p| {
            p.file_name()
                .is_some_and(|s| s.eq_ignore_ascii_case(&row.name))
                && p.parent()
                    .is_some_and(|v| v.as_os_str().eq_ignore_ascii_case(parent.as_os_str()))
        })
    }
}
struct Work {
    path: PathBuf,
    parent: u32,
}
fn walk(
    builder: &mut Builder,
    mut pending: Vec<Work>,
    policy: &Policy,
    stats: &mut Stats,
    c: &AtomicBool,
    progress: &mut dyn FnMut(Stats),
) -> io::Result<()> {
    if pending.is_empty() {
        return Ok(());
    }
    let (sender, rx) = sync_channel::<Work>(32);
    let rx = Mutex::new(rx);
    let (out, results) = channel();
    thread::scope(|scope| {
        let tx = sender;
        for _ in 0..16 {
            let out = out.clone();
            let rx = &rx;
            scope.spawn(move || {
                let mut buf = vec![0u64; 8192];
                loop {
                    let Ok(work) = rx.lock().unwrap_or_else(|e| e.into_inner()).recv() else {
                        break;
                    };
                    if c.load(Ordering::Relaxed) {
                        break;
                    }
                    let rows = read(&work.path, &mut buf, c);
                    if out.send((work, rows)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(out);
        let mut running = 0;
        let mut priority = vec![];
        loop {
            if c.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            while running < 32 {
                let Some(work) = priority.pop().or_else(|| pending.pop()) else {
                    break;
                };
                tx.send(work).map_err(|_| cancelled())?;
                running += 1
            }
            if running == 0 {
                break;
            }
            let (work, rows) = results.recv().map_err(|_| cancelled())?;
            running -= 1;
            stats.reread += 1;
            let rows = match rows {
                Ok(v) => v,
                Err(e) if work.parent == 0 => return Err(e),
                Err(_) => continue,
            };
            let preferred = policy
                .profile
                .as_ref()
                .is_some_and(|p| work.path.starts_with(p));
            for row in rows {
                if policy.skip(&work.path, &row) {
                    continue;
                }
                let id = builder.add(work.parent, &row)?;
                if row.attrs & 16 != 0 {
                    stats.folders += 1;
                    if row.attrs & 0x400 == 0 {
                        let next = Work {
                            path: work.path.join(&row.name),
                            parent: id,
                        };
                        if preferred
                            || policy
                                .profile
                                .as_ref()
                                .is_some_and(|p| p.starts_with(&next.path))
                        {
                            priority.push(next)
                        } else {
                            pending.push(next)
                        }
                    }
                } else {
                    stats.files += 1
                }
            }
            if stats.reread.is_multiple_of(256) {
                progress(*stats)
            }
        }
        drop(tx);
        Ok(())
    })
}
fn changed(d: &Drive, j: &Journal, c: &AtomicBool) -> Option<Vec<usize>> {
    let start = d.meta(48) as i64;
    if j.data.UsnJournalID != d.meta(40) || start < j.data.FirstUsn || start > j.data.NextUsn {
        return None;
    }
    let mut parents = HashSet::new();
    let mut missing = false;
    j.changes(start, c, |_, p, _| {
        if p == 0 || parents.len() > 250000 {
            missing = true
        } else {
            parents.insert(p);
        }
    })?;
    if missing {
        return None;
    }
    let mut affected = vec![];
    let mut total = 0;
    for (i, &a) in d.attrs().iter().enumerate() {
        if a & 0x410 != 16 {
            continue;
        }
        total += 1;
        if parents.contains(&d.ids()[i]) {
            affected.push(i)
        }
    }
    if affected.len() > 32.max(total / 5) {
        return None;
    }
    // Listing children does not report the directory's own modification time.
    for i in 0..affected.len() {
        affected.push(d.parents()[affected[i]] as usize)
    }
    affected.sort_unstable();
    affected.dedup();
    Some(affected)
}
// Keep the old parent-before-child order and remap surviving parents. New
// directories go through the same parallel walker as an initial build.
fn merge(
    d: &Drive,
    dirty: &[usize],
    policy: &Policy,
    b: &mut Builder,
    c: &AtomicBool,
    stats: &mut Stats,
) -> io::Result<Vec<Work>> {
    let mut pending = vec![];
    let mut updates = HashMap::new();
    let mut buf = vec![0; 8192];
    for &i in dirty {
        let dir = d.path(i);
        let mut replacement = HashMap::new();
        stats.reread += 1;
        match read(&dir, &mut buf, c) {
            Ok(rows) => {
                for row in rows {
                    if !policy.skip(&dir, &row) {
                        replacement.insert(row.name.clone(), row);
                    }
                }
            }
            Err(e) if i == 0 => return Err(e),
            Err(_) => {}
        }
        updates.insert(i, replacement);
    }
    let mut ids = vec![u32::MAX; d.n];
    ids[0] = 0;
    for i in 1..d.n {
        if i % 4096 == 0 && c.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let parent = d.parents()[i] as usize;
        let mapped = ids[parent];
        if mapped == u32::MAX {
            continue;
        }
        let row = if let Some(items) = updates.get_mut(&parent) {
            let name = os(d.name(i)).ok_or_else(invalid)?;
            let Some(entry) = items.get(&name) else {
                continue;
            };
            if entry.id != d.ids()[i] || (entry.attrs ^ d.attrs()[i]) & 0x410 != 0 {
                continue;
            }
            items.remove(&name).ok_or_else(invalid)?
        } else {
            Row {
                name: os(d.name(i)).ok_or_else(invalid)?,
                size: d.sizes()[i],
                modified: d.times()[i],
                attrs: d.attrs()[i],
                id: d.ids()[i],
            }
        };
        ids[i] = b.add(mapped, &row)?;
        if row.attrs & 16 != 0 {
            stats.folders += 1
        } else {
            stats.files += 1
        }
    }
    for (i, items) in updates {
        if ids[i] == u32::MAX {
            continue;
        }
        let dir = d.path(i);
        for row in items.into_values() {
            let parent = b.add(ids[i], &row)?;
            if row.attrs & 16 != 0 {
                stats.folders += 1;
                if row.attrs & 0x400 == 0 {
                    pending.push(Work {
                        path: dir.join(row.name),
                        parent,
                    })
                }
            } else {
                stats.files += 1
            }
        }
    }
    Ok(pending)
}
fn install(tmp: &Path, path: &Path) -> io::Result<()> {
    if fs::rename(tmp, path).is_ok() {
        return Ok(());
    }
    let backup = path.with_extension(format!("{}.old", std::process::id()));
    fs::rename(path, &backup)?;
    if let Err(e) = fs::rename(tmp, path) {
        let _ = fs::rename(&backup, path);
        return Err(e);
    }
    let _ = fs::remove_file(backup);
    Ok(())
}
pub fn update(o: &Options, c: &AtomicBool, progress: &mut dyn FnMut(Stats)) -> io::Result<Stats> {
    let mut stats = Stats::default();
    fs::create_dir_all(&o.dir)?;
    let dir = fs::canonicalize(&o.dir)?;
    let mutex = Owned(unsafe {
        CreateMutexW(
            None,
            false,
            &HSTRING::from(format!("Local\\FileIndex-{:016x}", hash(&dir))),
        )?
    });
    if !matches!(
        unsafe { WaitForSingleObject(mutex.0, 0) },
        WAIT_OBJECT_0 | WAIT_ABANDONED
    ) {
        return Ok(stats);
    }
    struct Guard(HANDLE);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                let _ = ReleaseMutex(self.0);
            }
        }
    }
    let _guard = Guard(mutex.0);
    let policy = Policy::new(o);
    let skip = hash(&policy.skip);
    for root in &o.drives {
        if c.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let root = std::path::absolute(root)?;
        let (row, serial) = root_row(&root)?;
        let path = o.dir.join(filename(&root));
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let journal = Journal::open(&root);
        let old = Drive::open(&path).ok().filter(|v| {
            v.meta(32) == serial && v.meta(56) == skip && v.ids()[0] == row.id && v.path(0) == root
        });
        let changes = old
            .as_ref()
            .zip(journal.as_ref())
            .and_then(|(d, j)| changed(d, j, c));
        if let (Some(d), Some(changed)) = (&old, &changes) {
            if changed.is_empty() {
                let files = d.counts()[0] as u64;
                stats.files += files;
                stats.folders += ((d.n - 1) as u64).saturating_sub(files);
                continue;
            }
        }
        let mut b = Builder::new(&o.dir, old.as_ref().map_or(0, |d| d.n + d.n / 20))?;
        b.add(0, &row)?;
        let pending = if let (Some(d), Some(dirty)) = (&old, &changes) {
            merge(d, dirty, &policy, &mut b, c, &mut stats)?
        } else {
            stats.rebuilt = true;
            vec![Work {
                path: root,
                parent: 0,
            }]
        };
        drop(old);
        progress(stats);
        walk(&mut b, pending, &policy, &mut stats, c, progress)?;
        if c.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let result = b
            .save(&tmp, serial, journal.as_ref(), skip, c)
            .and_then(|_| {
                if c.load(Ordering::Relaxed) {
                    Err(cancelled())
                } else {
                    install(&tmp, &path)
                }
            });
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result?;
        progress(stats)
    }
    Ok(stats)
}

#[derive(Default)]
pub struct Index {
    drives: Vec<Drive>,
}
impl Index {
    pub fn open(dir: &Path) -> Self {
        let mut paths: Vec<_> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|v| v.path())
            .filter(|p| {
                p.extension().is_some_and(|v| v == "idx")
                    && p.file_name()
                        .is_some_and(|s| s.to_string_lossy().starts_with("drive-"))
            })
            .collect();
        paths.sort();
        Self {
            drives: paths
                .iter()
                .filter_map(|p| Drive::open(p).ok())
                .take(256)
                .collect(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn len(&self) -> usize {
        self.drives.iter().map(|d| d.n - 1).sum()
    }
    pub fn updated(&self) -> i64 {
        self.drives
            .iter()
            .map(|v| v.meta(24) as i64)
            .max()
            .unwrap_or_default()
    }
    pub fn info(&self, id: Id) -> Option<Info> {
        let d = self.drives.get(id.drive as usize)?;
        let i = id.at as usize;
        if i >= d.n {
            return None;
        }
        Some(Info {
            path: d.path(i),
            size: d.sizes()[i],
            files: d.counts()[i] as u64,
            modified: d.times()[i],
            attrs: d.attrs()[i],
        })
    }
    pub fn find(&self, path: &Path) -> Option<Id> {
        for (drive, d) in self.drives.iter().enumerate() {
            let root = d.path(0);
            if root.as_os_str().eq_ignore_ascii_case(path.as_os_str()) {
                return Some(Id {
                    drive: drive as u8,
                    at: 0,
                });
            }
            let name = path.file_name()?.as_encoded_bytes();
            for i in 1..d.n {
                if d.name(i).eq_ignore_ascii_case(name)
                    && d.path(i).as_os_str().eq_ignore_ascii_case(path.as_os_str())
                {
                    return Some(Id {
                        drive: drive as u8,
                        at: i as u32,
                    });
                }
            }
        }
        None
    }
    pub fn children(&self, folder: Id) -> Vec<Id> {
        let Some(d) = self.drives.get(folder.drive as usize) else {
            return vec![];
        };
        let mut ids: Vec<_> = d
            .parents()
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, v)| **v == folder.at)
            .map(|(i, _)| Id {
                at: i as u32,
                drive: folder.drive,
            })
            .collect();
        ids.sort_unstable_by_key(|v| std::cmp::Reverse(d.sizes()[v.at as usize]));
        ids
    }
    pub fn search(&self, q: &Query, limit: usize, c: &AtomicBool) -> Found {
        let mut all = vec![];
        let mut total = 0;
        let today = (timestamp() + 11_644_473_600) / 86_400;
        let word = q
            .words
            .iter()
            .filter(|w| w.is_ascii() && !w.is_empty() && !w.contains(['*', '?']))
            .max_by_key(|v| v.len())
            .map(|v| v.as_bytes());
        for (drive, d) in self.drives.iter().enumerate() {
            if c.load(Ordering::Relaxed) {
                break;
            }
            let workers = thread::available_parallelism()
                .map_or(1, usize::from)
                .min(8)
                .min(d.n.div_ceil(10000));
            let step = d.n.div_ceil(workers);
            thread::scope(|scope| {
                let mut threads = vec![];
                for start in (1..d.n).step_by(step) {
                    let end = (start + step).min(d.n);
                    threads.push(scope.spawn(move || {
                        let mut heap = std::collections::BinaryHeap::new();
                        let mut count = 0;
                        let simple = word.is_some() && q.is_plain() && q.words.len() == 1;
                        let mut consider = |i: usize| {
                            let name = d.name(i);
                            if simple {
                                count += 1;
                                if limit == 0 {
                                    return;
                                }
                                // Once the heap contains a page of stronger matches, a non-prefix
                                // hit cannot improve it. It still contributes to the exact total.
                                if heap.len() >= limit
                                    && heap.peek().is_some_and(
                                        |std::cmp::Reverse((score, _, _))| *score > 20000 + LIFT,
                                    )
                                    && !name[0].eq_ignore_ascii_case(&q.words[0].as_bytes()[0])
                                {
                                    return;
                                }
                            }
                            let attrs = d.attrs()[i];
                            let time = d.times()[i];
                            let dot = memchr::memrchr(b'.', name);
                            let ext = dot.map_or(&[][..], |v| &name[v + 1..]);
                            if !simple && !q.matches(name, ext, d.sizes()[i], time, attrs) {
                                return;
                            }
                            if !q.path.is_empty() || q.within.is_some() {
                                let path = d.path(d.parents()[i] as usize);
                                if let Some(dir) = &q.within {
                                    if !path.starts_with(dir) {
                                        return;
                                    }
                                }
                                if !q.path.is_empty() {
                                    let path = path.to_string_lossy().to_lowercase();
                                    if !q.path.iter().all(|s| path.contains(s)) {
                                        return;
                                    }
                                }
                            }
                            if !simple {
                                count += 1;
                            }
                            if limit == 0 {
                                return;
                            }
                            let score = if q.words.is_empty() {
                                0
                            } else {
                                rank(d, i, q, name, dot, today)
                            };
                            let key = std::cmp::Reverse((score, time, std::cmp::Reverse(i)));
                            if heap.len() < limit {
                                heap.push(key)
                            } else if heap.peek().is_some_and(|v| *v > key) {
                                heap.pop();
                                heap.push(key)
                            }
                        };
                        if let Some(w) = word {
                            let offsets = d.offsets();
                            let from = offsets[start] as usize;
                            let to = offsets.get(end).map_or(d.names().len(), |v| *v as usize);
                            let mut at = start;
                            let mut skip = 0;
                            scan(&d.names()[from..to], w, c, |pos| {
                                let hit = pos + from;
                                if hit < skip {
                                    return;
                                }
                                if w.len() < 3 {
                                    while at + 1 < end && offsets[at + 1] as usize <= hit {
                                        at += 1
                                    }
                                } else {
                                    at += offsets[at..end]
                                        .partition_point(|v| *v as usize <= hit)
                                        .saturating_sub(1)
                                }
                                skip = offsets.get(at + 1).map_or(to, |v| *v as usize);
                                consider(at)
                            });
                        } else {
                            for i in start..end {
                                if i % 512 == 0 && c.load(Ordering::Relaxed) {
                                    break;
                                }
                                consider(i)
                            }
                        }
                        (count, heap)
                    }))
                }
                for h in threads {
                    if let Ok((count, heap)) = h.join() {
                        total += count;
                        for std::cmp::Reverse((score, time, std::cmp::Reverse(at))) in heap {
                            all.push((
                                Hit {
                                    id: Id {
                                        drive: drive as u8,
                                        at: at as u32,
                                    },
                                    score,
                                },
                                time,
                            ))
                        }
                    }
                }
            });
        }
        all.sort_unstable_by_key(|(hit, t)| {
            (
                std::cmp::Reverse(hit.score),
                std::cmp::Reverse(*t),
                hit.id.drive,
                hit.id.at,
            )
        });
        all.truncate(limit);
        Found {
            total,
            hits: all.into_iter().map(|v| v.0).collect(),
        }
    }
}
/// The most a match can gain apart from how well the name fits.
const LIFT: i32 = 200;
/// File times count in steps of 100 ns.
const DAY: u64 = 864_000_000_000;
/// How likely it is that this is the one that is meant. How well the name fits comes first, but
/// something in a program's own folders only counts when hardly anything else fits.
fn rank(d: &Drive, i: usize, q: &Query, name: &[u8], dot: Option<usize>, today: i64) -> i32 {
    let mut score: i32 = 0;
    for word in &q.words {
        let needle = word.as_bytes();
        if needle.is_empty() {
            continue;
        }
        let tier = if name.eq_ignore_ascii_case(needle) {
            5
        } else if dot.is_some_and(|v| name[..v].eq_ignore_ascii_case(needle)) {
            4
        } else if name
            .get(..needle.len())
            .is_some_and(|v| v.eq_ignore_ascii_case(needle))
        {
            3
        } else if name
            .windows(needle.len())
            .enumerate()
            .skip(1)
            .any(|(i, s)| {
                (b" -_.".contains(&name[i - 1])
                    || name[i - 1].is_ascii_lowercase() && name[i].is_ascii_uppercase())
                    && s.eq_ignore_ascii_case(needle)
            })
        {
            2
        } else {
            1
        };
        score = score.saturating_add(tier * 10000).min(2_000_000_000)
    }
    let penalty = d.array::<u8>(40)[i];
    let buried = penalty & 128 != 0;
    score -= i32::from(penalty & 127) * 6;
    // What was changed lately is looked for more often.
    let fresh = match today - (d.times()[i] / DAY) as i64 {
        ..=7 => 180,
        8..=30 => 120,
        31..=180 => 60,
        _ => 0,
    };
    score - (name.len().min(256) as i32) * 10
        + i32::from(d.attrs()[i] & 16 != 0) * 20
        + fresh
        - i32::from(buried) * 35000 * q.words.len().max(1) as i32
}
// Fold ASCII case in parallel. NUL separators and the full comparison in
// Query::matches reject candidates spanning names or differing in punctuation.
fn scan(bytes: &[u8], needle: &[u8], cancel: &AtomicBool, mut hit: impl FnMut(usize)) {
    if bytes.len() < needle.len() {
        return;
    }
    let n = bytes.len() - needle.len() + 1;
    let mut i = 0;
    let a = needle[0] | 32;
    let b = needle[needle.len() - 1] | 32;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::*;
        macro_rules! vector {
            ($width:expr,$load:ident,$splat:ident,$or:ident,$eq:ident,$and:ident,$mask:ident) => {
                while i + $width <= n {
                    if i % 65536 == 0 && cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let ptr = bytes.as_ptr().add(i);
                    let bits = $splat(32);
                    let left = $eq($or($load(ptr.cast()), bits), $splat(a as i8));
                    let right = $eq(
                        $or($load(ptr.add(needle.len() - 1).cast()), bits),
                        $splat(b as i8),
                    );
                    let mut mask = $mask($and(left, right)) as u32;
                    while mask != 0 {
                        let j = i + mask.trailing_zeros() as usize;
                        if bytes[j..j + needle.len()].eq_ignore_ascii_case(needle) {
                            hit(j)
                        }
                        mask &= mask - 1
                    }
                    i += $width
                }
            };
        }
        if is_x86_feature_detected!("avx2") {
            vector!(
                32,
                _mm256_loadu_si256,
                _mm256_set1_epi8,
                _mm256_or_si256,
                _mm256_cmpeq_epi8,
                _mm256_and_si256,
                _mm256_movemask_epi8
            )
        }
        vector!(
            16,
            _mm_loadu_si128,
            _mm_set1_epi8,
            _mm_or_si128,
            _mm_cmpeq_epi8,
            _mm_and_si128,
            _mm_movemask_epi8
        )
    }
    while i < n {
        if bytes[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            hit(i)
        }
        i += 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    static RUN: AtomicBool = AtomicBool::new(false);
    fn q(text: &str) -> Query {
        Query::parse(text, 133600000000000000, |_| None, |_| 1)
    }
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "index-test-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn updates() {
        let tmp = Temp::new();
        let root = tmp.0.join("sample");
        let o = Options {
            dir: tmp.0.join("cache"),
            drives: vec![root.clone()],
            skip: vec![],
        };
        let dir = root.join("work");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir(root.join("Windows.old")).unwrap();
        for name in [
            "Report.pdf",
            "reportArchive.pdf",
            "Résumé.txt",
            "Invoice 2024.xlsx",
            "redReport.doc",
        ] {
            fs::write(dir.join(name), [1, 2, 3]).unwrap()
        }
        let s = update(&o, &RUN, &mut |_| {}).unwrap();
        assert_eq!(s.files, 5);
        let old = Index::open(&o.dir);
        assert_eq!(old.len(), 6);
        let root_id = old.find(&root).unwrap();
        assert_eq!(old.info(root_id).unwrap().size, 15);
        assert_eq!(old.children(root_id).len(), 1);
        for (text, count) in [
            ("report", 3),
            ("REPORT ext:pdf", 2),
            ("é", 1),
            ("invoice 2024", 1),
            ("in:work *.pdf", 2),
            ("is:folder", 1),
        ] {
            let hits = old.search(&q(text), 1, &RUN);
            assert_eq!(hits.total, count, "{text}");
            assert_eq!(hits.hits.len(), 1)
        }
        let best = old.search(&q("report"), 10, &RUN).hits[0];
        assert_eq!(old.info(best.id).unwrap().path, dir.join("Report.pdf"));
        fs::remove_file(dir.join("Report.pdf")).unwrap();
        fs::write(dir.join("Résumé.txt"), [4; 50]).unwrap();
        fs::create_dir(dir.join("new")).unwrap();
        fs::write(dir.join("new/new.txt"), [1, 2]).unwrap();
        let changed = update(&o, &RUN, &mut |_| {}).unwrap();
        assert_eq!(changed.files, 5);
        let index = Index::open(&o.dir);
        assert_eq!(old.len(), 6);
        assert_eq!(index.len(), 7);
        let mut fresh = o.clone();
        fresh.dir = tmp.0.join("fresh");
        update(&fresh, &RUN, &mut |_| {}).unwrap();
        let fresh = Index::open(&fresh.dir);
        let snapshot = |i: &Index| {
            let mut v: Vec<_> = i
                .search(&q(""), 100, &RUN)
                .hits
                .iter()
                .map(|h| i.info(h.id).unwrap())
                .collect();
            // Windows notes a folder's own change a moment after it happened.
            v.iter_mut().filter(|f| f.attrs & 16 != 0).for_each(|f| f.modified = 0);
            v.sort_by(|a, b| a.path.cmp(&b.path));
            v
        };
        assert_eq!(snapshot(&fresh), snapshot(&index));
        assert!(index
            .search(&q(""), 1, &AtomicBool::new(true))
            .hits
            .is_empty());
    }
    #[test]
    fn own_files_come_first() {
        let t = Temp::new();
        let root = t.0.join("disk");
        for (dir, name) in [
            (".gradle/dists/report", "report.txt"),
            ("AppData/Local/Tool", "report.pdf"),
            ("Work/node_modules/report", "index.js"),
            ("Documents", "Report 2024.docx"),
            ("Documents/Old", "Yearly report.docx"),
            ("Documents", "Notepad tips.txt"),
            ("Windows/System32", "notepad.exe"),
            ("ProgramData/Microsoft/Windows/Start Menu/Programs", "Notepad.lnk"),
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join(name), [1]).unwrap()
        }
        let o = Options {
            dir: t.0.join("idx"),
            drives: vec![root],
            skip: vec![],
        };
        update(&o, &RUN, &mut |_| {}).unwrap();
        let index = Index::open(&o.dir);
        let find = |text: &str, n: usize| {
            let found = index.search(&q(text), n, &RUN);
            let path = |h: &Hit| index.info(h.id).unwrap().path;
            found.hits.iter().map(|h| path(h).file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>()
        };
        assert_eq!(find("report", 2), ["Report 2024.docx", "Yearly report.docx"]);
        assert_eq!(find("report", 10).len(), 6);
        assert_eq!(find("notepad", 3), ["Notepad.lnk", "Notepad tips.txt", "notepad.exe"]);
    }
    #[test]
    fn corrupt() {
        let t = Temp::new();
        let root = t.0.join("input");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("file"), [42]).unwrap();
        let o = Options {
            dir: t.0.join("idx"),
            drives: vec![root.clone()],
            skip: vec![],
        };
        update(&o, &RUN, &mut |_| {}).unwrap();
        let file = o.dir.join(filename(&root));
        let data = fs::read(&file).unwrap();
        for n in [0, 1, 7, 16, 80, data.len() - 1] {
            fs::write(&file, &data[..n]).unwrap();
            assert!(Index::open(&o.dir).is_empty())
        }
        for offset in [0, 8, 16, HEADER + 24 * 2 + 4, HEADER + 28 * 2 + 4] {
            let mut damaged = data.clone();
            damaged[offset..offset + 4].fill(255);
            fs::write(&file, damaged).unwrap();
            assert!(Index::open(&o.dir).is_empty())
        }
    }
    #[test]
    fn vector() {
        for word in ["e", "repo", "report", "helpMe", "[x]"] {
            let blob = "e Report test report helpMe [X] repo".repeat(100);
            let mut hits = vec![];
            scan(blob.as_bytes(), word.as_bytes(), &RUN, |i| hits.push(i));
            assert_eq!(
                hits,
                blob.as_bytes()
                    .windows(word.len())
                    .enumerate()
                    .filter_map(|(i, v)| v.eq_ignore_ascii_case(word.as_bytes()).then_some(i))
                    .collect::<Vec<_>>()
            )
        }
    }
    #[test]
    #[ignore]
    fn drive_bench() {
        use std::time::Instant;
        use windows::Win32::System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            Threading::GetCurrentProcess,
        };
        fn memory() -> usize {
            let mut p = PROCESS_MEMORY_COUNTERS_EX::default();
            unsafe {
                GetProcessMemoryInfo(
                    GetCurrentProcess(),
                    (&mut p as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
                    size_of_val(&p) as u32,
                )
                .unwrap()
            }
            p.PrivateUsage >> 20
        }
        let t = Temp::new();
        let o = Options {
            dir: t.0.join("idx"),
            drives: vec![PathBuf::from(r"C:\")],
            skip: vec![],
        };
        let mut peak = 0;
        let start = Instant::now();
        let stats = update(&o, &RUN, &mut |_| peak = peak.max(memory())).unwrap();
        let elapsed = start.elapsed();
        let bytes = fs::metadata(o.dir.join(filename(&o.drives[0])))
            .unwrap()
            .len();
        println!("build {stats:?} {elapsed:?}, {bytes} bytes, sampled private {peak} MiB");
        let index = Index::open(&o.dir);
        assert!(!index.is_empty());
        for s in ["report", "e", "ext:pdf", "invoice 2024"] {
            let query = q(s);
            let mut times = vec![];
            for _ in 0..7 {
                let start = Instant::now();
                std::hint::black_box(index.search(&query, 100, &RUN));
                times.push(start.elapsed())
            }
            times.sort();
            println!("{s} median {:?}", times[3])
        }
        fs::write(t.0.join("new.txt"), b"sample").unwrap();
        peak = 0;
        let start = Instant::now();
        let stats = update(&o, &RUN, &mut |_| peak = peak.max(memory())).unwrap();
        println!(
            "update {stats:?} {:?}, sampled private {peak} MiB",
            start.elapsed()
        );
        let newer = Index::open(&o.dir);
        assert!(newer.find(&t.0.join("new.txt")).is_some());
    }
}
