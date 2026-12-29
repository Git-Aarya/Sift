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

/// How many kinds of files [`Index::contents`] can tell apart.
pub const KINDS: usize = 32;

/// What part of a folder adds up to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sum {
    pub size: u64,
    pub files: u64,
}

/// What is below a folder.
#[derive(Debug, Clone, Default)]
pub struct Contents {
    /// How much there is of each kind.
    pub kinds: [Sum; KINDS],
    /// The parts that were asked about, without those of them that are inside another one, and
    /// the kind that takes up the most room in each.
    pub parts: Vec<(Sum, u8)>,
    /// The same for everything that is in none of them.
    pub rest: (Sum, u8),
    /// Bytes of files that are only online and take up no room here. Not in the numbers above.
    pub online: u64,
    /// The largest files, largest first.
    pub largest: Vec<Id>,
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
const MAGIC: &[u8; 8] = b"FILEIDX5";
const WIDTH: usize = 45;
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

const ADD_LIMIT: usize = 4 << 20;
const ROW_LIMIT: usize = 20000;
#[cfg(test)]
thread_local! {static MERGE_AT:std::cell::Cell<usize>=const{std::cell::Cell::new(ROW_LIMIT)};}
fn limit() -> usize {
    #[cfg(test)]
    {
        MERGE_AT.get()
    }
    #[cfg(not(test))]
    {
        ROW_LIMIT
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Values {
    size: u64,
    modified: u64,
    attrs: u32,
    count: u32,
    hint: u8,
}
struct Added {
    name: OsString,
    parent: usize,
    id: u64,
    values: Values,
}
#[derive(Default)]
struct Delta {
    // None marks a removed base row. Appended rows have their own values.
    edits: HashMap<usize, Option<Values>>,
    bits: Vec<u64>,
    added: Vec<Added>,
    removed: usize,
    stamp: Option<(u64, u64)>,
}
impl Delta {
    fn touched(&self, i: usize) -> bool {
        self.bits
            .get(i / 64)
            .is_some_and(|word| word & (1u64 << (i % 64)) != 0)
    }
    fn set(&mut self, i: usize, value: Option<Values>, base: usize) {
        if i >= base {
            if let Some(v) = value {
                self.added[i - base].values = v;
                return;
            }
        }
        if self.bits.len() <= i / 64 {
            self.bits.resize((base + self.added.len()).div_ceil(64), 0)
        }
        self.bits[i / 64] |= 1u64 << (i % 64);
        if value.is_none() && !self.edits.get(&i).is_some_and(Option::is_none) {
            self.removed += 1
        }
        self.edits.insert(i, value);
    }
    fn rows(&self) -> usize {
        self.edits.len() + self.added.len()
    }
}
fn valid_name(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= 131072
        && bytes != b".."
        && bytes != b"."
        && !bytes.iter().any(|v| matches!(v, 0 | b'/' | b'\\' | b':'))
        && (bytes.is_ascii() || os(bytes).is_some())
}

impl Drive {
    fn end(&self) -> usize {
        self.n + self.delta.added.len()
    }
    fn len(&self) -> usize {
        self.end() - 1 - self.delta.removed
    }
    fn parent(&self, i: usize) -> usize {
        if i < self.n {
            self.parents()[i] as usize
        } else {
            self.delta.added[i - self.n].parent
        }
    }
    fn file_id(&self, i: usize) -> u64 {
        if i < self.n {
            self.ids()[i]
        } else {
            self.delta.added[i - self.n].id
        }
    }
    fn values(&self, i: usize) -> Option<Values> {
        if self.delta.touched(i) {
            return self.delta.edits[&i];
        }
        if i >= self.n {
            return self.delta.added.get(i - self.n).map(|r| r.values);
        }
        Some(Values {
            size: self.sizes()[i],
            modified: self.times()[i],
            attrs: self.attrs()[i],
            count: self.counts()[i],
            hint: self.array::<u8>(44)[i],
        })
    }
    fn alive(&self, i: usize) -> bool {
        !self.delta.touched(i) || self.delta.edits[&i].is_some()
    }
    fn root_stats(&self, stats: &mut Stats) {
        let files = self.values(0).map_or(0, |v| v.count as u64);
        stats.files += files;
        stats.folders += (self.len() as u64).saturating_sub(files);
    }
    fn encode(&self, j: &Journal) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        out.extend(b"FILEADD1");
        for n in [
            self.meta(64),
            self.meta(32),
            self.meta(40),
            timestamp() as u64,
            j.data.NextUsn as u64,
            self.delta.added.len() as u64,
            self.delta.edits.len() as u64,
        ] {
            out.extend(n.to_le_bytes())
        }
        let put = |out: &mut Vec<u8>, v: Values| {
            out.extend(v.size.to_le_bytes());
            out.extend(v.modified.to_le_bytes());
            out.extend(v.attrs.to_le_bytes());
            out.extend(v.count.to_le_bytes());
            out.push(v.hint)
        };
        for a in &self.delta.added {
            out.extend((a.parent as u32).to_le_bytes());
            out.extend(a.id.to_le_bytes());
            put(&mut out, a.values);
            let name = a.name.as_encoded_bytes();
            out.extend((name.len() as u32).to_le_bytes());
            out.extend(name);
            if out.len() > ADD_LIMIT {
                return Err(invalid());
            }
        }
        for (&i, &edit) in &self.delta.edits {
            out.extend((i as u32).to_le_bytes());
            out.push(edit.is_some() as u8);
            if let Some(v) = edit {
                put(&mut out, v)
            }
        }
        out.extend(hash(&out).to_le_bytes());
        Ok(out)
    }
    fn read_delta(&self, path: &Path) -> Option<Delta> {
        use std::io::Read;
        let f = File::open(path.with_extension("add")).ok()?;
        let mut bytes = Vec::new();
        f.take(ADD_LIMIT as u64 + 1).read_to_end(&mut bytes).ok()?;
        if !(72..=ADD_LIMIT).contains(&bytes.len()) {
            return None;
        }
        let end = bytes.len() - 8;
        let b = &bytes[..end];
        if &b[..8] != b"FILEADD1"
            || word(b, 8) != self.meta(64)
            || word(b, 16) != self.meta(32)
            || word(b, 24) != self.meta(40)
            || word(b, 40) < self.meta(48)
            || hash(b) != word(&bytes, end)
        {
            return None;
        }
        let n = usize::try_from(word(b, 48)).ok()?;
        let m = usize::try_from(word(b, 56)).ok()?;
        if n.checked_add(m)? > ROW_LIMIT {
            return None;
        }
        let mut delta = Delta {
            stamp: Some((word(b, 32), word(b, 40))),
            ..Default::default()
        };
        let mut rest = &b[64..];
        fn take<const N: usize>(rest: &mut &[u8]) -> Option<[u8; N]> {
            let (a, b) = rest.split_at_checked(N)?;
            *rest = b;
            a.try_into().ok()
        }
        fn u32le(rest: &mut &[u8]) -> Option<u32> {
            Some(u32::from_le_bytes(take(rest)?))
        }
        fn values(rest: &mut &[u8]) -> Option<Values> {
            Some(Values {
                size: u64::from_le_bytes(take(rest)?),
                modified: u64::from_le_bytes(take(rest)?),
                attrs: u32le(rest)?,
                count: u32le(rest)?,
                hint: take::<1>(rest)?[0],
            })
        }
        for i in self.n..self.n + n {
            let parent = u32le(&mut rest)? as usize;
            if parent >= i {
                return None;
            }
            let attrs = if parent < self.n {
                self.attrs()[parent]
            } else {
                delta.added[parent - self.n].values.attrs
            };
            if attrs & 0x410 != 16 {
                return None;
            }
            let id = u64::from_le_bytes(take(&mut rest)?);
            let values = values(&mut rest)?;
            let length = u32le(&mut rest)? as usize;
            let (bytes, tail) = rest.split_at_checked(length)?;
            rest = tail;
            if !valid_name(bytes) {
                return None;
            }
            delta.added.push(Added {
                name: os(bytes)?,
                parent,
                id,
                values,
            });
        }
        for _ in 0..m {
            let i = u32le(&mut rest)? as usize;
            if i >= self.n + n || delta.touched(i) {
                return None;
            }
            let edit = match take::<1>(&mut rest)?[0] {
                0 if i != 0 => None,
                1 if i < self.n => {
                    let v = values(&mut rest)?;
                    if (v.attrs ^ self.attrs()[i]) & 0x410 != 0 {
                        return None;
                    }
                    Some(v)
                }
                _ => return None,
            };
            delta.set(i, edit, self.n);
        }
        rest.is_empty().then_some(delta)
    }
}

impl Drive {
    fn adjust(&mut self, mut parent: usize, old: (u64, u32), new: (u64, u32)) -> io::Result<()> {
        if old == new {
            return Ok(());
        }
        loop {
            let mut v = self.values(parent).ok_or_else(invalid)?;
            v.size = v.size.saturating_sub(old.0).saturating_add(new.0);
            v.count = v.count.saturating_sub(old.1).saturating_add(new.1);
            self.delta.set(parent, Some(v), self.n);
            if parent == 0 {
                return Ok(());
            }
            parent = self.parent(parent)
        }
    }
    fn append(&mut self, parent: usize, row: Row, pending: &mut Vec<usize>) -> io::Result<()> {
        let dir = row.attrs & 16 != 0;
        let prior = self.values(parent).ok_or_else(invalid)?.hint;
        let hint = hint(prior, &row, false);
        let values = Values {
            size: if dir { 0 } else { row.size },
            count: u32::from(!dir),
            modified: row.modified,
            attrs: row.attrs,
            hint,
        };
        self.adjust(parent, (0, 0), (values.size, values.count))?;
        if row.attrs & 0x410 == 16 {
            pending.push(self.end())
        }
        self.delta.added.push(Added {
            name: row.name,
            id: row.id,
            parent,
            values,
        });
        Ok(())
    }
    // Parents always precede children, so a deleted branch only needs one forward pass.
    fn update_rows(
        &mut self,
        dirty: &[usize],
        root: &Row,
        policy: &Policy,
        c: &AtomicBool,
    ) -> io::Result<Option<u64>> {
        let mut pending = Vec::new();
        let mut buf = vec![0; 8192];
        let mut reread = 0;
        let mut orphaned = false;
        let mut v = self.values(0).ok_or_else(invalid)?;
        if v.modified != root.modified || v.attrs != root.attrs {
            v.modified = root.modified;
            v.attrs = root.attrs;
            self.delta.set(0, Some(v), self.n);
        }
        for &i in dirty {
            if c.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let mut p = i;
            while p != 0 && self.alive(p) {
                p = self.parent(p)
            }
            if p != 0 {
                continue;
            }
            let dir = self.path(i);
            if dir.as_os_str().is_empty() {
                return Err(invalid());
            }
            let current = match read(&dir, &mut buf, c) {
                Ok(rows) => rows,
                Err(e) if i == 0 => return Err(e),
                Err(_) => Vec::new(),
            };
            reread += 1;
            let mut rows: HashMap<OsString, Row> = current
                .into_iter()
                .filter(|v| !policy.skip(&dir, v))
                .map(|row| (row.name.clone(), row))
                .collect();
            let prior = self.values(i).ok_or_else(invalid)?.hint;
            for child in self.child_rows(i) {
                let old = self.values(child).ok_or_else(invalid)?;
                let name = os(self.name(child)).ok_or_else(invalid)?;
                if let Some(row) = rows
                    .get(&name)
                    .filter(|r| r.id == self.file_id(child) && (r.attrs ^ old.attrs) & 0x410 == 0)
                {
                    let updated = Values {
                        modified: row.modified,
                        attrs: row.attrs,
                        hint: hint(prior, row, false),
                        size: if row.attrs & 16 != 0 {
                            old.size
                        } else {
                            row.size
                        },
                        ..old
                    };
                    // A directory hidden or revealed by an attribute change also reranks its descendants.
                    if old.attrs & 16 != 0 && old.hint != updated.hint {
                        return Ok(None);
                    }
                    if old != updated {
                        self.adjust(i, (old.size, old.count), (updated.size, updated.count))?;
                        self.delta.set(child, Some(updated), self.n);
                    }
                    rows.remove(&name);
                } else {
                    self.adjust(i, (old.size, old.count), (0, 0))?;
                    self.delta.set(child, None, self.n);
                    orphaned |= old.attrs & 16 != 0;
                }
                if self.delta.rows() > limit() {
                    return Ok(None);
                }
            }
            for row in rows.into_values() {
                self.append(i, row, &mut pending)?;
                if self.delta.rows() > limit() {
                    return Ok(None);
                }
            }
        }
        if orphaned {
            for i in 1..self.end() {
                if i % 4096 == 0 && c.load(Ordering::Relaxed) {
                    return Err(cancelled());
                }
                if !self.alive(self.parent(i)) && self.alive(i) {
                    self.delta.set(i, None, self.n);
                    if self.delta.rows() > limit() {
                        return Ok(None);
                    }
                }
            }
        }
        while let Some(parent) = pending.pop() {
            if c.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let dir = self.path(parent);
            reread += 1;
            if let Ok(rows) = read(&dir, &mut buf, c) {
                for row in rows {
                    if !policy.skip(&dir, &row) {
                        self.append(parent, row, &mut pending)?;
                        if self.delta.rows() > limit() {
                            return Ok(None);
                        }
                    }
                }
            }
        }
        Ok(Some(reread))
    }
}

struct Drive {
    map: Mapping,
    n: usize,
    delta: Delta,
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
        let mut d = Self {
            map,
            n,
            delta: Delta::default(),
        };
        let offsets = d.offsets();
        let parents = d.parents();
        let names = d.names();
        if offsets[0] != 0 || parents[0] != 0 {
            return Err(invalid());
        }
        // A branch-free reduction lets the compiler compare several rows together.
        let bad = offsets.windows(2).zip(&parents[1..]).enumerate().fold(
            false,
            |bad, (i, (pair, &parent))| {
                bad | (pair[1] <= pair[0])
                    | !(2..=131073).contains(&pair[1].wrapping_sub(pair[0]))
                    | (parent as usize > i)
            },
        );
        if bad || !(2..=131073).contains(&names.len().saturating_sub(offsets[n - 1] as usize)) {
            return Err(invalid());
        }
        // A damaged root must never lead a search result to another drive.
        let root = d.path(0);
        if d.name(0).contains(&0)
            || !root.is_absolute()
            || d.attrs()[0] & 0x410 != 16
            || path.file_name() != Some(std::ffi::OsStr::new(&filename(&root)))
        {
            return Err(invalid());
        }
        d.delta = d.read_delta(path).unwrap_or_default();
        Ok(d)
    }
    /// Whether sizes and links fit together. This reads a lot more of the file, so it is left to
    /// updates, which make a damaged one again.
    fn is_sound(&self) -> bool {
        let (parents, first, sizes) = (self.parents(), self.array::<u32>(40), self.sizes());
        let counts = self.counts();
        counts[0] < self.n as u32 && (1..self.n).all(|i| {
            let parent = parents[i] as usize;
            // Siblings in several runs have no direct link. Otherwise it leads to the first one.
            let starts = i == 1 || parents[i - 1] != parents[i];
            sizes[i] <= sizes[parent]
                && counts[i] <= counts[parent]
                && (self.attrs()[i] & 16 != 0 || counts[i] == 1)
                && (!starts || first[parent] == i as u32 || first[parent] == u32::MAX)
        })
    }
    fn meta(&self, i: usize) -> u64 {
        if let Some((time, usn)) = self.delta.stamp {
            match i {
                24 => return time,
                48 => return usn,
                _ => (),
            }
        }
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
        if i >= self.n {
            return self.delta.added[i - self.n].name.as_encoded_bytes();
        }
        let a = self.offsets()[i] as usize;
        let b = self
            .offsets()
            .get(i + 1)
            .map_or(self.names().len(), |v| *v as usize);
        &self.names()[a..b - 1]
    }

    fn child_rows(&self, i: usize) -> Vec<usize> {
        if i >= self.end() || !self.alive(i) {
            return Vec::new();
        }
        let mut result = Vec::new();
        if i < self.n {
            let start = self.array::<u32>(40)[i] as usize;
            let parents = self.parents();
            if start == u32::MAX as usize {
                result.extend((1..self.n).filter(|&k| parents[k] as usize == i && self.alive(k)))
            } else if start > 0 {
                for (k, &parent) in parents.iter().enumerate().skip(start) {
                    if parent as usize != i {
                        break;
                    }
                    if self.alive(k) {
                        result.push(k)
                    }
                }
            }
        }
        result.extend((self.n..self.end()).filter(|&k| self.parent(k) == i && self.alive(k)));
        result
    }
    fn path(&self, mut i: usize) -> PathBuf {
        let mut parts = vec![];
        let mut bytes = 0;
        while i > 0 {
            let name = self.name(i);
            bytes += name.len() + 1;
            if bytes > 131072 || !valid_name(name) {
                return PathBuf::new();
            }
            parts.push(i);
            i = self.parent(i)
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
fn hint(prior: u8, row: &Row, root: bool) -> u8 {
    let dir = row.attrs & 16 != 0;
    let name = row.name.as_encoded_bytes();
    // Where programs keep their own things. The start menu is in there too, and is what people
    // mean when they type the name of a program.
    let hidden = !(root || dir && name.eq_ignore_ascii_case(b"start menu"))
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
    ((prior & 127) + 1).min(127) | (u8::from(hidden) << 7)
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
        self.hints.push(hint(prior, row, index == 0));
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
        file: File,
        serial: u64,
        j: Option<&Journal>,
        skip: u64,
        c: &AtomicBool,
    ) -> io::Result<()> {
        // Normally siblings are contiguous. A merge may add a second run to a parent.
        let mut first = vec![0u32; self.parents.len()];
        for i in (1..self.parents.len()).rev() {
            let slot = &mut first[self.parents[i] as usize];
            *slot = if *slot == 0 || *slot as usize == i + 1 {
                i as u32
            } else {
                u32::MAX
            };
            let parent = self.parents[i] as usize;
            self.sizes[parent] = self.sizes[parent].saturating_add(self.sizes[i]);
            self.counts[parent] = self.counts[parent].saturating_add(self.counts[i])
        }
        let mut w = BufWriter::new(file);
        w.write_all(MAGIC)?;
        for n in [
            self.parents.len() as u64,
            self.used as u64,
            timestamp() as u64,
            serial,
            j.map_or(0, |j| j.data.UsnJournalID),
            j.map_or(0, |j| j.data.NextUsn as u64),
            skip,
            hash((
                std::process::id(),
                SystemTime::now(),
                self.parents.len(),
                serial,
            )),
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
        array!(first);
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

fn same_name(a: &[u8], b: &[u8]) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    if a.is_ascii() && b.is_ascii() {
        return false;
    }
    match (std::str::from_utf8(a), std::str::from_utf8(b)) {
        (Ok(a), Ok(b)) => a.to_lowercase() == b.to_lowercase(),
        _ => false,
    }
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
                .is_some_and(|s| same_name(s.as_encoded_bytes(), name))
                && p.parent()
                    .is_some_and(|v| same_name(v.as_os_str().as_encoded_bytes(), parent.as_os_str().as_encoded_bytes()))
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
    if parents.is_empty() {
        return Some(affected);
    }
    for i in 0..d.end() {
        if i % 8192 == 0 && c.load(Ordering::Relaxed) {
            return None;
        }
        let attrs = if i < d.n {
            d.attrs()[i]
        } else {
            d.delta.added[i - d.n].values.attrs
        };
        if attrs & 0x410 != 16 || !d.alive(i) {
            continue;
        }
        total += 1;
        if parents.contains(&d.file_id(i)) {
            affected.push(i)
        }
    }
    if affected.len() > 32.max(total / 5) {
        return None;
    }
    // Listing children does not report the directory's own modification time.
    for i in 0..affected.len() {
        affected.push(d.parent(affected[i]))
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
        if dir.as_os_str().is_empty() {
            return Err(invalid());
        }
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
    let mut ids = vec![u32::MAX; d.end()];
    ids[0] = 0;
    for i in 1..d.end() {
        if i % 4096 == 0 && c.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let Some(values) = d.values(i) else { continue };
        let parent = d.parent(i);
        let mapped = ids[parent];
        if mapped == u32::MAX {
            continue;
        }
        if !valid_name(d.name(i)) {
            return Err(invalid());
        }
        let row = if let Some(items) = updates.get_mut(&parent) {
            let name = os(d.name(i)).ok_or_else(invalid)?;
            let Some(entry) = items.get(&name) else {
                continue;
            };
            if entry.id != d.file_id(i) || (entry.attrs ^ values.attrs) & 0x410 != 0 {
                continue;
            }
            items.remove(&name).ok_or_else(invalid)?
        } else {
            Row {
                name: os(d.name(i)).ok_or_else(invalid)?,
                size: values.size,
                modified: values.modified,
                attrs: values.attrs,
                id: d.file_id(i),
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
    // Keep a mapped previous generation reachable by its readers without a gap in the file name.
    let file = File::options().access_mode(DELETE.0).open(tmp)?;
    let dest = std::path::absolute(path)?;
    let name: Vec<u16> = dest.as_os_str().encode_wide().collect();
    let size = size_of::<FILE_RENAME_INFO>() + name.len() * 2;
    let mut buffer = vec![0u64; size.div_ceil(8)];
    unsafe {
        let p = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        (*p).Anonymous.Flags = 3; // Replace if present, using POSIX rename semantics.
        (*p).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*p).FileName).cast(),
            name.len(),
        );
        SetFileInformationByHandle(handle(&file), FileRenameInfoEx, p.cast(), size as u32)?;
    }
    Ok(())
}

fn write_delta(path: &Path, tmp: &Path, data: &[u8], c: &AtomicBool) -> io::Result<()> {
    let mut f = File::create_new(tmp)?;
    let save = || {
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        if c.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        install(tmp, &path.with_extension("add"))
    };
    let result = save();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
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
    let mut keep = HashSet::new();
    for root in &o.drives {
        if c.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let root = std::path::absolute(root)?;
        let (row, serial) = root_row(&root)?;
        let path = o.dir.join(filename(&root));
        keep.insert(path.clone());
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let journal = Journal::open(&root);
        let mut old = Drive::open(&path).ok().filter(|v| {
            v.meta(32) == serial
                && v.meta(56) == skip
                && v.ids()[0] == row.id
                && v.path(0) == root
                && v.is_sound()
        });
        let changes = old
            .as_ref()
            .zip(journal.as_ref())
            .and_then(|(d, j)| changed(d, j, c));
        if let (Some(d), Some(dirty), Some(j)) = (&mut old, &changes, &journal) {
            if dirty.is_empty() && d.meta(48) == j.data.NextUsn as u64 {
                d.root_stats(&mut stats);
                continue;
            }
            if let Some(reread) = d.update_rows(dirty, &row, &policy, c)? {
                if let Ok(data) = d.encode(j) {
                    if data.len() <= ADD_LIMIT && d.delta.rows() <= limit() {
                        write_delta(&path, &tmp, &data, c)?;
                        d.root_stats(&mut stats);
                        stats.reread += reread;
                        progress(stats);
                        continue;
                    }
                }
            }
            // The partial edits above have never been published. Merge from the original snapshot.
            old = Some(Drive::open(&path)?);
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
            .save(File::create_new(&tmp)?, serial, journal.as_ref(), skip, c)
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
        let _ = fs::remove_file(path.with_extension("add"));
        progress(stats)
    }
    // What nobody wants to search any more. A drive that is only away may come back.
    for path in files(&o.dir).into_iter().filter(|p| !keep.contains(p)) {
        let Ok(old) = Drive::open(&path) else { continue };
        let age = timestamp() - old.meta(24) as i64;
        if !is_there(&old.path(0)) && age < AWAY {
            continue;
        }
        let added = old.delta.stamp.is_some();
        drop(old);
        if fs::remove_file(&path).is_ok() && added {
            let _ = fs::remove_file(path.with_extension("add"));
        }
    }
    Ok(stats)
}

/// How long the files of a drive that is away are kept, in the unit of `timestamp`.
const AWAY: i64 = 60 * 86400;

/// Whether the drive that something is on is connected. This doesn't wake it up.
fn is_there(p: &Path) -> bool {
    use std::path::{Component, Prefix};
    match p.components().next() {
        Some(Component::Prefix(x)) => match x.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                let all = unsafe { GetLogicalDrives() };
                all >> (d.to_ascii_uppercase() - b'A') & 1 != 0
            }
            _ => true,
        },
        _ => true,
    }
}

/// One for each drive.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<_> = fs::read_dir(dir)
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
    all.sort();
    all
}

#[derive(Default)]
pub struct Index {
    drives: Vec<Drive>,
}
impl Index {
    /// Everything on the drives that are connected.
    pub fn open(dir: &Path) -> Self {
        Self {
            drives: files(dir)
                .iter()
                .filter_map(|p| Drive::open(p).ok())
                .filter(|d| is_there(&d.path(0)))
                .take(256)
                .collect(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn len(&self) -> usize {
        self.drives.iter().map(Drive::len).sum()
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
        let v = d.values(i)?;
        let path = d.path(i);
        if path.as_os_str().is_empty() {
            return None;
        }
        Some(Info {
            path,
            size: v.size,
            files: v.count as u64,
            modified: v.modified,
            attrs: v.attrs,
        })
    }
    pub fn find(&self, path: &Path) -> Option<Id> {
        'drive: for (drive, d) in self.drives.iter().enumerate() {
            let root = d.path(0);
            let mut pieces = path.components();
            for part in root.components() {
                if !pieces
                    .next()
                    .is_some_and(|v| same_name(v.as_os_str().as_encoded_bytes(), part.as_os_str().as_encoded_bytes()))
                {
                    continue 'drive;
                }
            }
            let mut at = 0;
            for component in pieces {
                let name = component.as_os_str().as_encoded_bytes();
                let children = d.child_rows(at);
                let Some(child) = children.iter().copied().find(|&i| d.name(i) == name)
                    .or_else(|| children.into_iter().find(|&i| same_name(d.name(i), name)))
                else {
                    continue 'drive;
                };
                at = child;
            }
            return Some(Id {
                drive: drive as u8,
                at: at as u32,
            });
        }
        None
    }
    pub fn children(&self, folder: Id) -> Vec<Id> {
        let Some(d) = self.drives.get(folder.drive as usize) else {
            return vec![];
        };
        let mut ids = d.child_rows(folder.at as usize);
        ids.sort_unstable_by_key(|&i| std::cmp::Reverse(d.values(i).map_or(0, |v| v.size)));
        ids.into_iter()
            .map(|at| Id {
                drive: folder.drive,
                at: at as u32,
            })
            .collect()
    }
    /// Adds up everything below a folder in one go. `parts` are things in it, at any depth, whose
    /// contents should be counted on their own. `kind` gives a number below [`KINDS`] for an
    /// extension.
    pub fn contents(
        &self,
        folder: Id,
        parts: &[Id],
        most: usize,
        kind: impl Fn(&[u8]) -> u8,
        c: &AtomicBool,
    ) -> Contents {
        let mut out = Contents::default();
        let Some(d) = self.drives.get(folder.drive as usize) else {
            return out;
        };
        let from = folder.at as usize;
        let rows = d.end().saturating_sub(from);
        // The part each row belongs to: 0 is outside the folder, 1 is in none of the parts.
        // Parents always precede children, so one pass forward is enough.
        let mut part = vec![0u16; rows];
        if rows == 0 {
            return out;
        }
        part[0] = 1;
        let parts = &parts[..parts.len().min(u16::MAX as usize - 2)];
        for (n, p) in parts.iter().enumerate() {
            if p.drive == folder.drive && (from + 1..d.end()).contains(&(p.at as usize)) {
                part[p.at as usize - from] = n as u16 + 2;
            }
        }
        let mut sums = vec![[Sum::default(); KINDS]; parts.len() + 1];
        let mut heap = std::collections::BinaryHeap::new();
        for i in from + 1..d.end() {
            if i % 16384 == 0 && c.load(Ordering::Relaxed) {
                break;
            }
            let parent = d.parent(i);
            if parent < from || part[parent - from] == 0 || !d.alive(i) {
                part[i - from] = 0;
                continue;
            }
            if part[i - from] == 0 {
                part[i - from] = part[parent - from];
            }
            let Some(v) = d.values(i) else { continue };
            if v.attrs & 16 != 0 {
                continue;
            }
            if v.attrs & ONLINE != 0 {
                out.online = out.online.saturating_add(v.size);
                continue;
            }
            let name = d.name(i);
            let ext = memchr::memrchr(b'.', name).map_or(&[][..], |at| &name[at + 1..]);
            let k = (kind(ext) as usize).min(KINDS - 1);
            for sum in [
                &mut out.kinds[k],
                &mut sums[part[i - from] as usize - 1][k],
            ] {
                sum.size = sum.size.saturating_add(v.size);
                sum.files += 1;
            }
            let key = std::cmp::Reverse((v.size, i));
            if heap.len() < most {
                heap.push(key)
            } else if heap.peek().is_some_and(|least| *least > key) {
                heap.pop();
                heap.push(key)
            }
        }
        let mut all = sums.into_iter().map(|kinds| {
            // The first of equal ones, so nothing at all doesn't count as the very last kind.
            let main = (0..KINDS).rev().max_by_key(|&k| kinds[k].size).unwrap_or(0);
            let sum = kinds.iter().fold(Sum::default(), |a, b| Sum {
                size: a.size.saturating_add(b.size),
                files: a.files + b.files,
            });
            (sum, main as u8)
        });
        out.rest = all.next().unwrap_or_default();
        out.parts = all.collect();
        out.largest = heap
            .into_sorted_vec()
            .into_iter()
            .map(|std::cmp::Reverse((_, at))| Id {
                drive: folder.drive,
                at: at as u32,
            })
            .collect();
        out
    }
    pub fn search(&self, q: &Query, limit: usize, c: &AtomicBool) -> Found {
        let mut all = vec![];
        let mut total = 0;
        let today = (timestamp() + 11_644_473_600) / 86_400;
        // Names can have the other apostrophe, so at first only what is next to it is looked for.
        let word = q
            .words
            .iter()
            .filter(|w| w.is_ascii() && !w.contains(['*', '?']))
            .flat_map(|w| w.split('\''))
            .filter(|w| !w.is_empty())
            .max_by_key(|v| v.len())
            .map(|v| v.as_bytes());
        let whole = q.words.iter().all(|w| !w.contains('\''));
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
                for start in (1..d.n.max(2)).step_by(step) {
                    let end = (start + step).min(d.n);
                    threads.push(scope.spawn(move || {
                        let mut heap = std::collections::BinaryHeap::new();
                        let mut count = 0;
                        let simple = whole && word.is_some() && q.is_plain() && q.words.len() == 1;
                        let mut consider = |i: usize, check: bool| {
                            if !d.alive(i) {
                                return;
                            }
                            let name = d.name(i);
                            if simple && check && !q.matches(name, &[], 0, 0, 0) {
                                return;
                            }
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
                            let Some(values) = d.values(i) else { return };
                            let attrs = values.attrs;
                            let time = values.modified;
                            let dot = memchr::memrchr(b'.', name);
                            let ext = dot.map_or(&[][..], |v| &name[v + 1..]);
                            if !simple && !q.matches(name, ext, values.size, time, attrs) {
                                return;
                            }
                            if !q.path.is_empty() || q.within.is_some() {
                                let path = d.path(d.parent(i));
                                if let Some(dir) = &q.within {
                                    let mut pieces = path.components();
                                    if !dir.components().all(|part| pieces.next().is_some_and(|p| {
                                        same_name(p.as_os_str().as_encoded_bytes(), part.as_os_str().as_encoded_bytes())
                                    })) {
                                        return;
                                    }
                                }
                                if !q.path.is_empty() {
                                    let path = path.to_string_lossy().to_lowercase().replace('\u{2019}', "'");
                                    if !q.matches_path(&path) {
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
                                rank(values, q, name, dot, today)
                            };
                            let key = std::cmp::Reverse((score, time, std::cmp::Reverse(i)));
                            if heap.len() < limit {
                                heap.push(key)
                            } else if heap.peek().is_some_and(|v| *v > key) {
                                heap.pop();
                                heap.push(key)
                            }
                        };
                        if let Some(w) = word.filter(|_| start < end) {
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
                                consider(at, !d.names()[hit].is_ascii())
                            });
                        } else {
                            for i in start..end {
                                if i % 512 == 0 && c.load(Ordering::Relaxed) {
                                    break;
                                }
                                consider(i, false)
                            }
                        }
                        if start == 1 {
                            for i in d.n..d.end() {
                                if i % 512 == 0 && c.load(Ordering::Relaxed) {
                                    break;
                                }
                                consider(i, true)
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
/// Attributes of files that are kept elsewhere until they are opened: OFFLINE, RECALL_ON_OPEN and
/// RECALL_ON_DATA_ACCESS.
const ONLINE: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
/// The most a match can gain apart from how well the name fits.
const LIFT: i32 = 200;
/// File times count in steps of 100 ns.
const DAY: u64 = 864_000_000_000;
/// How likely it is that this is the one that is meant. How well the name fits comes first, but
/// something in a program's own folders only counts when hardly anything else fits.
fn rank(values: Values, q: &Query, name: &[u8], dot: Option<usize>, today: i64) -> i32 {
    let mut score: i32 = 0;
    let other = q.words.iter().any(|w| w.contains('\'')).then(|| query::straight(name)).flatten();
    let (name, dot) = other.as_ref().map_or((name, dot), |n| (n.as_slice(), memchr::memrchr(b'.', n)));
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
    let penalty = values.hint;
    let buried = penalty & 128 != 0;
    score -= i32::from(penalty & 127) * 6;
    // What was changed lately is looked for more often.
    let fresh = match today - (values.modified / DAY) as i64 {
        ..=7 => 180,
        8..=30 => 120,
        31..=180 => 60,
        _ => 0,
    };
    let score = score - (name.len().min(256) as i32) * 10 + i32::from(values.attrs & 16 != 0) * 20 + fresh;
    let words = i32::try_from(q.words.len().max(1)).unwrap_or(i32::MAX);
    score.saturating_sub((i32::from(buried) * 35000).saturating_mul(words))
}
// Fold ASCII case in parallel. NUL separators and the full comparison in
// Query::matches reject candidates spanning names or differing in punctuation.
fn scan(bytes: &[u8], needle: &[u8], cancel: &AtomicBool, mut hit: impl FnMut(usize)) {
    let n = (bytes.len() + 1).saturating_sub(needle.len());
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
                    let raw = $load(ptr.cast());
                    let left = $eq($or(raw, bits), $splat(a as i8));
                    let right = $eq(
                        $or($load(ptr.add(needle.len() - 1).cast()), bits),
                        $splat(b as i8),
                    );
                    // A high bit also nominates the name, since an accent can hide any letter.
                    let mut mask = $mask($or(raw, $and(left, right))) as u32;
                    while mask != 0 {
                        let j = i + mask.trailing_zeros() as usize;
                        if !bytes[j].is_ascii() || bytes[j..j + needle.len()].eq_ignore_ascii_case(needle) {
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
    while i < bytes.len() {
        if !bytes[i].is_ascii() || i < n && bytes[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            hit(i)
        }
        i += 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deselected_drive_disappears() {
        let t = Temp::new();
        let mut o = Options { dir: t.0.join("cache"), drives: vec![t.0.join("a"), t.0.join("b")], skip: vec![] };
        for root in &o.drives {
            fs::create_dir(root).unwrap();
            fs::write(root.join("note"), []).unwrap();
        }
        update(&o, &RUN, &mut |_| {}).unwrap();
        let old = Index::open(&o.dir);
        let other = o.dir.join(filename(&o.drives.pop().unwrap())).with_extension("add");
        fs::write(&other, b"unrelated").unwrap();
        update(&o, &RUN, &mut |_| {}).unwrap();
        assert_eq!(Index::open(&o.dir).search(&q("note"), 5, &RUN).total, 1);
        assert_eq!(fs::read(other).unwrap(), b"unrelated");
        assert_eq!(old.len(), 2);
    }

    #[test]
    fn a_drive_that_is_away() {
        let t = Temp::new();
        let mut o = Options { dir: t.0.join("cache"), drives: vec![t.0.join("a"), t.0.join("b")], skip: vec![] };
        for root in &o.drives {
            fs::create_dir(root).unwrap();
            fs::write(root.join("note"), []).unwrap();
        }
        update(&o, &RUN, &mut |_| {}).unwrap();
        // The second one is on a drive that isn't there now.
        let all = unsafe { GetLogicalDrives() };
        let free = (b'A'..=b'Z').rev().find(|l| all >> (l - b'A') & 1 == 0).unwrap();
        let old = o.drives.pop().unwrap().into_os_string().into_string().unwrap();
        let new = format!("{}{}", free as char, &old[1..]);
        let mut data = fs::read(o.dir.join(filename(Path::new(&old)))).unwrap();
        let at = data.windows(old.len()).position(|w| w == old.as_bytes()).unwrap();
        data[at] = free;
        fs::remove_file(o.dir.join(filename(Path::new(&old)))).unwrap();
        let away = o.dir.join(filename(Path::new(&new)));
        fs::write(&away, &data).unwrap();
        assert!(Drive::open(&away).is_ok());
        assert_eq!(Index::open(&o.dir).search(&q("note"), 5, &RUN).total, 1);
        update(&o, &RUN, &mut |_| {}).unwrap();
        assert!(away.exists(), "it may come back");
        // Nobody has seen it for a long time.
        data[24..32].copy_from_slice(&(timestamp() - AWAY).to_le_bytes());
        fs::write(&away, &data).unwrap();
        update(&o, &RUN, &mut |_| {}).unwrap();
        assert!(!away.exists());
    }

    #[test]
    fn damaged_count_is_rebuilt() {
        let t = Temp::new();
        let root = t.0.join("input");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("file"), [42]).unwrap();
        let o = Options { dir: t.0.join("cache"), drives: vec![root.clone()], skip: vec![] };
        update(&o, &RUN, &mut |_| {}).unwrap();
        let file = o.dir.join(filename(&root));
        let mut data = fs::read(&file).unwrap();
        data[HEADER + 36 * 2..HEADER + 36 * 2 + 4].fill(255);
        fs::write(file, data).unwrap();
        assert!(!Index::open(&o.dir).drives[0].is_sound());
        assert_eq!(update(&o, &RUN, &mut |_| {}).unwrap().files, 1);
    }

    #[test]
    fn temp_name_taken() {
        let t = Temp::new();
        let root = t.0.join("input");
        fs::create_dir(&root).unwrap();
        let o = Options { dir: t.0.join("cache"), drives: vec![root.clone()], skip: vec![] };
        fs::create_dir(&o.dir).unwrap();
        let dest = o.dir.join(filename(&root));
        let tmp = dest.with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&tmp, "another writer").unwrap();
        assert!(update(&o, &RUN, &mut |_| {}).is_err());
        assert_eq!(fs::read(&tmp).unwrap(), b"another writer");
        assert!(write_delta(&dest, &tmp, b"delta", &RUN).is_err());
        assert_eq!(fs::read(&tmp).unwrap(), b"another writer");
    }

    #[test]
    fn accented_paths() {
        let t = Temp::new();
        let root = t.0.join("input");
        fs::create_dir_all(root.join("Études")).unwrap();
        fs::write(root.join("Études/NOTE.txt"), []).unwrap();
        let o = Options { dir: t.0.join("cache"), drives: vec![root.clone()], skip: vec![] };
        update(&o, &RUN, &mut |_| {}).unwrap();
        let index = Index::open(&o.dir);
        assert!(index.find(&root.join("études/note.txt")).is_some());
        assert_eq!(index.search(&q("in:etudes note"), 1, &RUN).total, 1);
        let mut query = q("note");
        query.within = Some(root.join("études"));
        assert_eq!(index.search(&query, 1, &RUN).total, 1);
        let o = Options { skip: vec![root.join("études")], ..o };
        update(&o, &RUN, &mut |_| {}).unwrap();
        assert!(Index::open(&o.dir).is_empty());
    }

    #[test]
    fn accented_names() {
        let t = Temp::new();
        let root = t.0.join("input");
        fs::create_dir(&root).unwrap();
        for name in ["Café.txt", "Cafe\u{301}.txt", "Cafe.txt", "Résumé.txt", "other"] {
            fs::write(root.join(name), []).unwrap();
        }
        let o = Options { dir: t.0.join("cache"), drives: vec![root], skip: vec![] };
        update(&o, &RUN, &mut |_| {}).unwrap();
        let index = Index::open(&o.dir);
        let found = index.search(&q("cafe"), 1, &RUN);
        assert_eq!(found.total, 3);
        assert!(index.info(found.hits[0].id).unwrap().path.ends_with("Cafe.txt"));
        assert_eq!(index.search(&q("café"), 0, &RUN).total, 2);
        assert_eq!(index.search(&q("resume ext:txt"), 0, &RUN).total, 1);
        assert_eq!(index.search(&q("resume"), 0, &RUN).total, 1);
    }

    #[test]
    fn either_apostrophe() {
        let t = Temp::new();
        let root = t.0.join("input");
        let names = ["Mom's list.txt", "Mom\u{2019}s list.txt", "Moms list.txt", "s mom", "The mom\u{2019}s.txt"];
        fs::create_dir_all(root.join("Dad\u{2019}s")).unwrap();
        names.iter().for_each(|n| fs::write(root.join(n), []).unwrap());
        fs::write(root.join("Dad\u{2019}s").join("note"), []).unwrap();
        let o = Options { dir: t.0.join("cache"), drives: vec![root], skip: vec![] };
        update(&o, &RUN, &mut |_| {}).unwrap();
        let x = Index::open(&o.dir);
        let find = |text: &str| {
            let found = x.search(&q(text), 9, &RUN);
            let mut names: Vec<_> = found.hits.iter().map(|h| x.info(h.id).unwrap().path.file_name().unwrap().to_string_lossy().into_owned()).collect();
            assert_eq!(names.len(), found.total);
            let last = names.pop();
            names.sort();
            names.extend(last);
            names
        };
        for typed in ["mom's", "mom\u{2019}s"] {
            assert_eq!(find(typed), [names[0], names[1], names[4]], "the one that starts with it comes first");
        }
        assert_eq!(find("'").len(), 4);
        assert_eq!(find("in:dad's note"), ["note"]);
        assert_eq!(find("mom").len(), 5);
    }

    #[test]
    fn long_hidden_query() {
        let values = Values { size: 1, modified: 0, attrs: 0, count: 1, hint: 128 };
        assert!(rank(values, &q(&"x ".repeat(62_000)), b"box", None, 0) < 0);
    }

    #[test]
    fn damaged_size_totals() {
        let t = Temp::new();
        let root = t.0.join("input");
        fs::create_dir(&root).unwrap();
        for file in ["a", "b"] { fs::write(root.join(file), [1]).unwrap(); }
        let o = Options { dir: t.0.join("cache"), drives: vec![root.clone()], skip: vec![] };
        update(&o, &RUN, &mut |_| {}).unwrap();
        let file = o.dir.join(filename(&root));
        let mut bytes = fs::read(&file).unwrap();
        bytes[HEADER + 8..HEADER + 16].fill(255);
        fs::write(&file, bytes).unwrap();
        let i = Index::open(&o.dir);
        let got = i.contents(i.find(&root).unwrap(), &[], 0, |_| 0, &RUN);
        assert_eq!(got.rest.0.size, u64::MAX);
    }

    #[test]
    fn damaged_drive_is_rebuilt() {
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
        let name = HEADER + WIDTH * 2 + root.as_os_str().as_encoded_bytes().len() - 1;
        // A child larger than the whole drive, a lost link to a child, and a different root.
        for (offset, bits) in [(HEADER + 8, 8), (HEADER + 40 * 2, 1), (name, 1)] {
            let mut broken = data.clone();
            broken[offset] ^= bits;
            fs::write(&file, broken).unwrap();
            assert_eq!(Index::open(&o.dir).is_empty(), offset == name, "{offset}");
            assert!(update(&o, &RUN, &mut |_| {}).unwrap().rebuilt, "{offset}");
            assert!(Index::open(&o.dir).find(&root.join("file")).is_some());
        }
    }

    static RUN: AtomicBool = AtomicBool::new(false);
    fn q(text: &str) -> Query {
        Query::parse(text, 133600000000000000, |_| None, |_| 1)
    }
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            // Tests that run side by side can ask for the time at the same moment.
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let (id, n) = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let p = std::env::temp_dir().join(format!("index-test-{id}-{n}"));
            let _ = fs::remove_dir_all(&p);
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
    fn adds_up() {
        let tmp = Temp::new();
        let root = tmp.0.join("sample");
        let o = Options {
            dir: tmp.0.join("cache"),
            drives: vec![root.clone()],
            skip: vec![],
        };
        let put = |name: &str, size: usize| {
            let p = root.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, vec![0; size]).unwrap()
        };
        put("all/films/long.mp4", 900);
        put("all/films/extra/short.mp4", 100);
        put("all/films/notes.txt", 10);
        put("all/letters/a.txt", 50);
        put("all/readme.txt", 5);
        put("outside.mp4", 5000);
        put("all/deep/deeper/film.mp4", 0);
        update(&o, &RUN, &mut |_| {}).unwrap();
        let check = |more: u64| {
            let ix = Index::open(&o.dir);
            let id = |name: &str| ix.find(&root.join(name)).unwrap();
            let kind = |ext: &[u8]| if ext == b"mp4" { 7 } else { 2 };
            let parts = [id("all/films"), id("all/films/extra"), id("all/letters")];
            let got = ix.contents(id("all"), &parts, 2, kind, &RUN);
            assert_eq!(got.kinds[7], Sum { size: 1000 + more, files: 3 + u64::from(more > 0) });
            // A folder with nothing but another folder in it.
            assert_eq!(ix.contents(id("all"), &[id("all/deep"), id("all/deep/deeper")], 2, kind, &RUN).parts[0], (Sum::default(), 0));
            assert_eq!(got.kinds[2], Sum { size: 65, files: 3 });
            assert_eq!(got.parts[0], (Sum { size: 910, files: 2 }, 7));
            assert_eq!(got.parts[1], (Sum { size: 100, files: 1 }, 7));
            assert_eq!(got.parts[2].0.size, 50 + more);
            assert_eq!(got.rest, (Sum { size: 5, files: 2 }, 2));
            assert_eq!(got.largest, [id("all/films/long.mp4"), if more > 0 { id("all/letters/new.mp4") } else { id("all/films/extra/short.mp4") }]);
        };
        check(0);
        // Added later, so it is in the small file beside the index.
        put("all/letters/new.mp4", 300);
        update(&o, &RUN, &mut |_| {}).unwrap();
        check(300);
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
            v.iter_mut()
                .filter(|f| f.attrs & 16 != 0)
                .for_each(|f| f.modified = 0);
            v.sort_by(|a, b| a.path.cmp(&b.path));
            v
        };
        assert_eq!(snapshot(&fresh), snapshot(&index));
        assert!(index
            .search(&q(""), 1, &AtomicBool::new(true))
            .hits
            .is_empty());
    }

    fn compare_indexes(a: &Index, b: &Index, root: &Path) {
        fn snapshot(index: &Index, text: &str) -> Vec<(Info, i32)> {
            let results = index.search(&q(text), usize::MAX, &RUN);
            assert_eq!(results.hits.len(), results.total);
            let mut rows: Vec<_> = results
                .hits
                .into_iter()
                .map(|hit| {
                    let mut info = index.info(hit.id).unwrap();
                    if info.attrs & 16 != 0 {
                        info.modified = 0
                    }
                    (info, hit.score)
                })
                .collect();
            rows.sort_by(|x, y| x.0.path.cmp(&y.0.path));
            rows
        }
        assert_eq!(a.len(), b.len());
        for term in [
            "",
            "hit",
            "txt",
            "is:folder",
            "ext:txt",
            "in:area0 hit",
            "size:>10",
            "é",
        ] {
            assert_eq!(snapshot(a, term), snapshot(b, term), "{term}");
        }
        let list = |idx: &Index, p: &Path| {
            let id = idx.find(p).expect("missing path");
            let info = idx.info(id).unwrap();
            let mut children = idx
                .children(id)
                .into_iter()
                .map(|v| idx.info(v).unwrap().path)
                .collect::<Vec<_>>();
            children.sort();
            (info.files, info.size, children)
        };
        assert_eq!(list(a, root), list(b, root));
        for (info, _) in snapshot(b, "") {
            assert_eq!(list(a, &info.path), list(b, &info.path));
        }
        assert!(a
            .info(Id {
                drive: 0,
                at: u32::MAX
            })
            .is_none());
    }

    #[test]
    fn repeated_changes() {
        let tmp = Temp::new();
        let root = tmp.0.join("root");
        let o = Options {
            dir: tmp.0.join("main"),
            drives: vec![root.clone()],
            skip: vec![],
        };
        for n in 0..6 {
            let path = root.join(format!("area{n}"));
            fs::create_dir_all(path.join("box/sub")).unwrap();
            fs::write(path.join("box/sub/hit.txt"), [n; 5]).unwrap();
            fs::write(path.join("é.txt"), [n; 1]).unwrap();
        }
        update(&o, &RUN, &mut |_| {}).unwrap();
        let base = o.dir.join(filename(&root));
        let add = base.with_extension("add");
        let original = Index::open(&o.dir);
        let initial = fs::read(&base).unwrap();
        let journal = Journal::open(&root).is_some();
        let mut seed = 1234u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) % 6
        };
        let mut boxes: Vec<_> = (0..6).map(|i| root.join(format!("area{i}/box"))).collect();
        let mut cached = None;
        for round in 0..12 {
            let a = next() as usize;
            let dir = root.join(format!("area{}", next()));
            let moved = dir.join(format!("hit-box{round}"));
            fs::rename(&boxes[a], &moved).unwrap();
            boxes[a] = moved;
            fs::write(boxes[a].join("sub/hit.txt"), vec![7; round + 9]).unwrap();
            fs::write(dir.join("é.txt"), vec![7; round + 12]).unwrap();
            let extra = dir.join(format!("added{round}/child"));
            fs::create_dir_all(&extra).unwrap();
            fs::write(extra.join("hit.txt"), vec![0; round + 1]).unwrap();
            if let Some(p) = cached.take() {
                fs::remove_dir_all(p).unwrap()
            }
            cached = extra.parent().map(Path::to_path_buf);
            let stats = update(&o, &RUN, &mut |_| {}).unwrap();
            let current = Index::open(&o.dir);
            assert_eq!(current.len(), (stats.files + stats.folders) as usize);
            if journal {
                assert!(!stats.rebuilt);
                assert!(add.exists());
                assert_eq!(fs::read(&base).unwrap(), initial);
                assert!(current.drives[0].delta.stamp.is_some());
            }
            let other = Options {
                dir: tmp.0.join(format!("fresh{round}")),
                ..o.clone()
            };
            update(&other, &RUN, &mut |_| {}).unwrap();
            compare_indexes(&current, &Index::open(&other.dir), &root);
            assert_eq!(
                original.info(original.find(&root).unwrap()).unwrap().size,
                36
            );
        }
        if !journal {
            return;
        }
        let old = Index::open(&o.dir);
        let valid = fs::read(&add).unwrap();
        for at in [0, 8, 16, 41, 60, valid.len() - 1] {
            let mut corrupt = valid.clone();
            corrupt[at] ^= 255;
            fs::write(&add, corrupt).unwrap();
            compare_indexes(&Index::open(&o.dir), &original, &root);
        }
        // Exercise the record checks independently of the checksum.
        for at in [64, 101, 105] {
            let mut damaged = valid.clone();
            let end = valid.len() - 8;
            if at == 105 {
                damaged[at] = b'/'
            } else {
                damaged[at..at + 4].fill(255)
            }
            let sum = hash(&damaged[..end]);
            damaged[end..].copy_from_slice(&sum.to_le_bytes());
            fs::write(&add, damaged).unwrap();
            assert!(Index::open(&o.dir).drives[0].delta.stamp.is_none());
        }
        fs::write(&add, &valid[..valid.len() / 2]).unwrap();
        assert!(Index::open(&o.dir).drives[0].delta.stamp.is_none());
        update(&o, &RUN, &mut |_| {}).unwrap();
        compare_indexes(&Index::open(&o.dir), &old, &root);
        MERGE_AT.set(1);
        fs::write(root.join("new.txt"), [7; 13]).unwrap();
        update(&o, &RUN, &mut |_| {}).unwrap();
        MERGE_AT.set(ROW_LIMIT);
        assert_ne!(fs::read(&base).unwrap(), initial);
        assert!(old.find(&root.join("new.txt")).is_none());
        // Simulate a crash after installing a fresh base but before cleaning up the previous side file.
        fs::write(&add, valid).unwrap();
        let merged = Index::open(&o.dir);
        assert!(merged.drives[0].delta.stamp.is_none());
        let final_options = Options {
            dir: tmp.0.join("final"),
            ..o.clone()
        };
        update(&final_options, &RUN, &mut |_| {}).unwrap();
        compare_indexes(&merged, &Index::open(&final_options.dir), &root);
        fs::write(root.join("area0/post-merge.txt"), [4; 18]).unwrap();
        update(&o, &RUN, &mut |_| {}).unwrap();
        let new = Options {
            dir: tmp.0.join("after"),
            ..o.clone()
        };
        update(&new, &RUN, &mut |_| {}).unwrap();
        compare_indexes(&Index::open(&o.dir), &Index::open(&new.dir), &root);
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
            (
                "ProgramData/Microsoft/Windows/Start Menu/Programs",
                "Notepad.lnk",
            ),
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
            found
                .hits
                .iter()
                .map(|h| path(h).file_name().unwrap().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            find("report", 2),
            ["Report 2024.docx", "Yearly report.docx"]
        );
        assert_eq!(find("report", 10).len(), 6);
        assert_eq!(
            find("notepad", 3),
            ["Notepad.lnk", "Notepad tips.txt", "notepad.exe"]
        );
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
        let sample = t.0.clone();
        let start = Instant::now();
        let index = Index::open(&o.dir);
        println!("open {:?}", start.elapsed());
        assert!(!index.is_empty());
        let start = Instant::now();
        let folder = index.find(&sample).expect("sample folder");
        println!("find {:?}", start.elapsed());
        let start = Instant::now();
        std::hint::black_box(index.children(folder));
        println!("children {:?}", start.elapsed());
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
        let path = o.dir.join(filename(&o.drives[0]));
        let written = fs::metadata(path.with_extension("add"))
            .or_else(|_| fs::metadata(&path))
            .unwrap()
            .len();
        println!("update bytes {written}");
        let start = Instant::now();
        let newer = Index::open(&o.dir);
        println!("open with changes {:?}", start.elapsed());
        assert!(newer.find(&t.0.join("new.txt")).is_some());
        for s in ["report", "e"] {
            let query = q(s);
            let mut times = vec![];
            for _ in 0..7 {
                let start = Instant::now();
                std::hint::black_box(newer.search(&query, 100, &RUN));
                times.push(start.elapsed());
            }
            times.sort();
            println!("with changes {s} median {:?}", times[3]);
        }
    }
}
