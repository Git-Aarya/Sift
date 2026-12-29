//! Files that exist only inside another program: attachments in Outlook, things in a ZIP that
//! Explorer has open, files on a remote desktop. They go straight to where they belong, piece by
//! piece, so a long film needs no memory.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use fileops::{Error, Progress};
use windows::core::{w, AgileReference, Interface};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::Ole::*;
use windows::Win32::UI::Shell::*;

use super::data::{bytes_of, etc, fetch, format};
use super::wide::{until_null, Wide};

/// What another program offers. Nothing of it is taken before [`Loose::save`].
#[derive(Clone)]
pub struct Loose {
    list: Arc<Vec<One>>,
    from: Arc<Source>,
    /// It came from strangers, says the other program.
    web: bool,
}

struct One {
    /// Below the folder it goes to. Every part is a name that Windows can have.
    path: PathBuf,
    dir: bool,
    size: Option<u64>,
    time: Option<SystemTime>,
    index: i32,
}

enum Source {
    /// The clipboard, with the number that changes when something else gets there.
    Clipboard(u32),
    /// A program that waits until everything was taken, and whether it was.
    Program(AgileReference<IDataObject>, AtomicBool),
    /// Copies that had to be made while it was dropped, called by their number.
    Copies(PathBuf),
    #[cfg(test)]
    Memory(Vec<Vec<u8>>),
}

impl Drop for Source {
    fn drop(&mut self) {
        match self {
            Source::Program(d, taken) => unsafe {
                if let Ok(d) = d.resolve().and_then(|d| d.cast::<IDataObjectAsyncCapability>()) {
                    // Never "moved", or some programs would delete what they have.
                    let (r, e) = if *taken.get_mut() { (S_OK, DROPEFFECT_COPY) } else { (E_ABORT, DROPEFFECT_NONE) };
                    let _ = d.EndOperation(r, None, e.0);
                }
            },
            Source::Copies(dir) => {
                // This can be the window's thread, and a virus scanner may still look at them.
                let dir = std::mem::take(dir);
                std::thread::spawn(move || longpath::clear(&dir));
            }
            _ => {}
        }
    }
}

impl std::fmt::Debug for Loose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Loose({:?})", self.list.iter().map(|o| &o.path).collect::<Vec<_>>())
    }
}
impl PartialEq for Loose {
    fn eq(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.from, &o.from)
    }
}

/// What came of it.
#[derive(Default, Debug)]
pub struct Saved {
    /// The files and folders that are new in the folder.
    pub made: Vec<PathBuf>,
    pub files: u64,
    pub bytes: u64,
    pub failed: Vec<(PathBuf, Error)>,
    pub stopped: bool,
}

const NOT_GIVEN: &str = "The other program didn\u{2019}t hand it over.";

fn not_given() -> Error {
    Error::Other(NOT_GIVEN.into())
}

/// OLE on this thread, as long as it lives.
struct Ole(bool);
impl Ole {
    fn new() -> Ole {
        Ole(unsafe { OleInitialize(None) }.is_ok())
    }
}
impl Drop for Ole {
    fn drop(&mut self) {
        if self.0 {
            unsafe { OleUninitialize() }
        }
    }
}

impl Loose {
    /// What is on the clipboard.
    pub fn copied(d: &IDataObject) -> Option<Loose> {
        let from = Source::Clipboard(unsafe { GetClipboardSequenceNumber() });
        listed(d).map(|(list, web)| Loose { list: Arc::new(list), from: Arc::new(from), web })
    }

    /// What is dropped on the window right now. Only a program that can wait is asked later, so
    /// everything else is taken at once.
    pub fn dropped(d: &IDataObject) -> Option<Loose> {
        let (list, web) = listed(d)?;
        let from = waits(d).unwrap_or_else(|| {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join("Sift").join("drop").join(std::format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            if std::fs::create_dir_all(&dir).is_ok() {
                for one in list.iter().filter(|o| !o.dir) {
                    // What fails is missing later, and is said then.
                    let _ = unsafe { take(d, one, &dir.join(one.index.to_string()), &mut |_| true) };
                }
            }
            Source::Copies(dir)
        });
        Some(Loose { list: Arc::new(list), from: Arc::new(from), web })
    }

    #[cfg(test)]
    pub fn memory(files: &[(&str, &[u8])]) -> Loose {
        let list = files.iter().enumerate().filter_map(|(i, f)| Some(One { path: below(f.0)?, dir: false, size: Some(f.1.len() as u64), time: None, index: i as i32 })).collect();
        Loose { list: Arc::new(list), from: Arc::new(Source::Memory(files.iter().map(|f| f.1.to_vec()).collect())), web: false }
    }

    /// The names that will be new in the folder.
    pub fn names(&self) -> Vec<PathBuf> {
        let mut all: Vec<PathBuf> = self.list.iter().filter_map(|o| o.path.iter().next()).map(PathBuf::from).collect();
        all.dedup();
        all
    }

    /// Writes all of it into a folder. Takes as long as the other program needs.
    pub fn save(self, to: &Path, stop: &dyn Fn() -> bool, tell: &mut dyn FnMut(Progress, &Path)) -> Saved {
        let _ole = Ole::new();
        let mut out = Saved::default();
        let object = match &*self.from {
            Source::Clipboard(n) if unsafe { GetClipboardSequenceNumber() } != *n => Err(Error::Other("Something else was copied in the meantime.".into())),
            Source::Clipboard(_) => unsafe { OleGetClipboard() }.map(Some).map_err(|_| not_given()),
            Source::Program(d, _) => d.resolve().map(Some).map_err(|_| not_given()),
            _ => Ok(None),
        };
        match object {
            Ok(d) => self.write(d.as_ref(), to, stop, tell, &mut out),
            Err(e) => out.failed.push((PathBuf::new(), e)),
        }
        if let Source::Program(_, taken) = &*self.from {
            taken.store(!out.made.is_empty(), Ordering::Relaxed);
        }
        // The other program is told that it can stop waiting, which needs OLE.
        drop(self);
        out
    }

    fn write(&self, d: Option<&IDataObject>, to: &Path, stop: &dyn Fn() -> bool, tell: &mut dyn FnMut(Progress, &Path), out: &mut Saved) {
        let mut p = Progress { total_files: self.list.iter().filter(|o| !o.dir).count() as u64, total_bytes: self.list.iter().filter_map(|o| o.size).fold(0, u64::saturating_add), ..Default::default() };
        // Folders that get another name because there is one with theirs. Nothing for the ones that
        // can't be made, which was said once.
        let mut tops: HashMap<OsString, Option<PathBuf>> = HashMap::new();
        let mut last = Instant::now();
        for one in self.list.iter() {
            if stop() {
                out.stopped = true;
                return;
            }
            let mut parts = one.path.iter();
            let Some(top) = parts.next() else { continue };
            let rest = parts.as_path();
            let deep = one.dir || rest.components().next().is_some();
            let place = if deep {
                let folder = match tops.get(top) {
                    Some(Some(f)) => f.clone(),
                    Some(None) => {
                        p.files += !one.dir as u64;
                        continue;
                    }
                    None => {
                        let f = fileops::free_name(&to.join(top));
                        if let Err(e) = std::fs::create_dir(&f) {
                            out.failed.push((top.into(), e.into()));
                            tops.insert(top.to_owned(), None);
                            p.files += !one.dir as u64;
                            continue;
                        }
                        out.made.push(f.clone());
                        tops.insert(top.to_owned(), Some(f.clone()));
                        f
                    }
                };
                folder.join(rest)
            } else {
                to.join(top)
            };
            if one.dir {
                if let Err(e) = std::fs::create_dir_all(&place) {
                    out.failed.push((one.path.clone(), e.into()));
                }
                continue;
            }
            // Not every program lists the folders themselves.
            if let Some(dir) = place.parent().filter(|_| deep) {
                let _ = std::fs::create_dir_all(dir);
            }
            let place = fileops::free_name(&place);
            tell(p, &one.path);
            let before = p.bytes;
            let mut go = |n: u64| {
                p.bytes = before.saturating_add(n);
                p.total_bytes = p.total_bytes.max(p.bytes);
                if last.elapsed() > Duration::from_millis(80) {
                    last = Instant::now();
                    tell(p, &one.path);
                }
                !stop()
            };
            let done = match (&*self.from, d) {
                (_, Some(d)) => unsafe { take(d, one, &place, &mut go) },
                (Source::Copies(dir), _) => hand_on(&dir.join(one.index.to_string()), &place, &mut go),
                #[cfg(test)]
                (Source::Memory(all), _) => pour(&mut &all[one.index as usize][..], &place, &mut go),
                _ => Err(not_given()),
            };
            match done {
                Ok(()) => {
                    if self.web {
                        let _ = std::fs::write(std::format!("{}:Zone.Identifier", place.display()), "[ZoneTransfer]\r\nZoneId=3\r\n");
                    }
                    if let Some(f) = one.time.and_then(|t| Some((t, File::options().write(true).open(&place).ok()?))) {
                        let _ = f.1.set_modified(f.0);
                    }
                    out.files += 1;
                    out.bytes = p.bytes;
                    if !deep {
                        out.made.push(place);
                    }
                }
                Err(Error::Stopped) => {
                    out.stopped = true;
                    return;
                }
                Err(e) => out.failed.push((one.path.clone(), e)),
            }
            p.files += 1;
        }
    }
}

/// Whether a program goes on giving after the mouse was let go, and has been told that it has to.
fn waits(d: &IDataObject) -> Option<Source> {
    unsafe {
        let a = d.cast::<IDataObjectAsyncCapability>().ok()?;
        if !a.GetAsyncMode().ok()?.as_bool() {
            return None;
        }
        let there = AgileReference::new(d).ok()?;
        a.StartOperation(None).ok()?;
        Some(Source::Program(there, AtomicBool::new(false)))
    }
}

/// The list that comes with files like these, and whether they are from strangers.
fn listed(d: &IDataObject) -> Option<(Vec<One>, bool)> {
    const ONE: usize = std::mem::size_of::<FILEDESCRIPTORW>();
    let b = unsafe { fetch(d, format(w!("FileGroupDescriptorW")), -1) }?;
    let n = u32::from_le_bytes(b.get(..4)?.try_into().ok()?) as usize;
    let mut list = Vec::new();
    for (i, b) in b[4..].chunks_exact(ONE).take(n).enumerate() {
        let f: FILEDESCRIPTORW = unsafe { std::ptr::read_unaligned(b.as_ptr() as *const _) };
        let (flags, name, attrs, time) = (f.dwFlags, f.cFileName, f.dwFileAttributes, f.ftLastWriteTime);
        let told = |bit: FD_FLAGS| flags & bit.0 as u32 != 0;
        let Some(path) = below(&until_null(&name)) else { continue };
        let ticks = (time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64;
        list.push(One {
            path,
            // Some say so without saying that they do.
            dir: attrs & 0x10 != 0,
            size: told(FD_FILESIZE).then_some((f.nFileSizeHigh as u64) << 32 | f.nFileSizeLow as u64),
            time: told(FD_WRITESTIME).then(|| since_1601(ticks)).flatten(),
            index: i as i32,
        });
    }
    let zone = unsafe { fetch(d, format(w!("ZoneIdentifier")), -1) }.and_then(|b| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?)));
    (!list.is_empty()).then_some((list, zone.is_some_and(|z| (3..=4).contains(&z))))
}

fn since_1601(ticks: u64) -> Option<SystemTime> {
    const UNIX: u64 = 116_444_736_000_000_000;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_nanos(ticks.checked_sub(UNIX)?.checked_mul(100)?))
}

/// Never outside the folder it is dropped on, whatever the other program says.
fn below(name: &str) -> Option<PathBuf> {
    let absolute = name.starts_with(['\\', '/']) || name.contains(':');
    let parts: Vec<&str> = name.split(['\\', '/']).map(str::trim).filter(|p| !matches!(*p, "" | "." | "..")).collect();
    let from = if absolute { parts.len().saturating_sub(1) } else { 0 };
    let path: PathBuf = parts[from..].iter().map(|p| connect::safe_file_name(p)).collect();
    (!path.as_os_str().is_empty()).then_some(path)
}

struct Stream(IStream);
impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        let r = unsafe { self.0.Read(b.as_mut_ptr() as *mut _, b.len() as u32, Some(&mut n)) };
        r.ok().map(|_| (n as usize).min(b.len())).map_err(|_| io::Error::other(NOT_GIVEN))
    }
}

/// One file out of another program. `go` hears how much is there, and answers whether to go on.
unsafe fn take(d: &IDataObject, one: &One, to: &Path, go: &mut dyn FnMut(u64) -> bool) -> Result<(), Error> {
    let contents = format(w!("FileContents"));
    // Some programs only answer when asked for exactly the one way they support.
    let ways = [TYMED_ISTREAM, TYMED_HGLOBAL, TYMED_ISTORAGE, TYMED(TYMED_ISTREAM.0 | TYMED_HGLOBAL.0 | TYMED_ISTORAGE.0)];
    let mut m = ways.iter().find_map(|t| d.GetData(&etc(contents, one.index, *t)).ok()).ok_or_else(not_given)?;
    let done = match TYMED(m.tymed as i32) {
        TYMED_ISTREAM => match &*m.u.pstm {
            Some(s) => {
                let _ = s.Seek(0, STREAM_SEEK_SET, None);
                pour(&mut Stream(s.clone()), to, go)
            }
            None => Err(not_given()),
        },
        TYMED_HGLOBAL => {
            // Memory comes in round sizes, so there may be a rest that isn't part of the file.
            let b = bytes_of(m.u.hGlobal);
            let n = one.size.map_or(b.len(), |n| b.len().min(n as usize));
            pour(&mut &b[..n], to, go)
        }
        // This is how Outlook hands over a mail.
        TYMED_ISTORAGE => match &*m.u.pstg {
            Some(s) => save_storage(s, to),
            None => Err(not_given()),
        },
        _ => Err(not_given()),
    };
    ReleaseStgMedium(&mut m);
    done
}

unsafe fn save_storage(s: &IStorage, to: &Path) -> Result<(), Error> {
    let mut made = std::ptr::null_mut();
    StgCreateStorageEx(Wide::new(to.as_os_str()).ptr(), STGM_FAILIFTHERE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE, STGFMT_DOCFILE, 0, None, None, &IStorage::IID, &mut made)?;
    let file = IStorage::from_raw(made);
    let done = s.CopyTo(None, None, &file).and_then(|_| file.Commit(STGC_DEFAULT.0 as u32));
    drop(file);
    done.map_err(|_| {
        longpath::clear(to);
        not_given()
    })
}

/// Writes a new file. When it doesn't become complete, there is none.
fn pour(from: &mut dyn Read, to: &Path, go: &mut dyn FnMut(u64) -> bool) -> Result<(), Error> {
    let mut file = File::options().write(true).create_new(true).open(to)?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut sum = 0;
    let done = loop {
        let n = match from.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(_) => break Err(not_given()),
        };
        if let Err(e) = file.write_all(&buf[..n]) {
            break Err(e.into());
        }
        sum += n as u64;
        if !go(sum) {
            break Err(Error::Stopped);
        }
    };
    drop(file);
    if done.is_err() {
        longpath::clear(to);
    }
    done
}

/// A copy that was made while it was dropped goes to its place.
fn hand_on(copy: &Path, to: &Path, go: &mut dyn FnMut(u64) -> bool) -> Result<(), Error> {
    if !copy.exists() {
        return Err(not_given());
    }
    if !to.exists() && std::fs::rename(copy, to).is_ok() {
        go(std::fs::metadata(to).map_or(0, |m| m.len()));
        return Ok(());
    }
    pour(&mut File::open(copy)?, to, go)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::mem::ManuallyDrop;
    use std::rc::Rc;
    use windows::core::{implement, Ref, BOOL, HRESULT, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::*;

    const FILM: usize = 3_000_000;
    const TIME: u64 = 133_000_000_000_000_000;

    /// Another program with a folder, a mail and some files to give away.
    #[implement(IDataObject, IDataObjectAsyncCapability)]
    struct Mail {
        waits: bool,
        /// What was said about waiting: begun, ended, and how it ended.
        said: Rc<Cell<(bool, bool, u32)>>,
        broken: bool,
    }

    fn film() -> Vec<u8> {
        (0..FILM).map(|i| (i / 7) as u8).collect()
    }

    /// A stream that breaks off halfway, like a remote desktop that lost its connection.
    #[implement(ISequentialStream, IStream)]
    struct Broken(Cell<u32>);
    impl ISequentialStream_Impl for Broken_Impl {
        fn Read(&self, to: *mut core::ffi::c_void, n: u32, got: *mut u32) -> HRESULT {
            self.0.set(self.0.get() + 1);
            unsafe {
                std::ptr::write_bytes(to as *mut u8, 1, n as usize);
                *got = if self.0.get() < 3 { n } else { 0 };
            }
            if self.0.get() < 3 { S_OK } else { E_FAIL }
        }
        fn Write(&self, _: *const core::ffi::c_void, _: u32, _: *mut u32) -> HRESULT {
            E_NOTIMPL
        }
    }
    impl IStream_Impl for Broken_Impl {
        fn Seek(&self, _: i64, _: STREAM_SEEK, _: *mut u64) -> windows::core::Result<()> {
            Ok(())
        }
        fn SetSize(&self, _: u64) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
            Ok(())
        }
        fn Revert(&self) -> windows::core::Result<()> {
            Ok(())
        }
        fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn Stat(&self, _: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn Clone(&self) -> windows::core::Result<IStream> {
            Err(E_NOTIMPL.into())
        }
    }

    impl Mail {
        fn list(&self) -> Vec<u8> {
            let all: &[(&str, u32, u64)] = &[
                ("Trip", 0x10, 0),
                ("Trip\\Day 1\\film.bin", 0x20, FILM as u64),
                ("Trip\\note.txt", 0x20, 5),
                ("same.txt", 0x20, 5),
                ("same.txt", 0x20, 5),
                ("..\\..\\up.txt", 0x20, 5),
                ("C:\\Windows\\hosts", 0x20, 5),
                ("Hello.msg", 0x20, 0),
                ("gone.txt", 0x20, 5),
            ];
            let mut b = (all.len() as u32).to_le_bytes().to_vec();
            for (name, attrs, size) in all {
                let mut f = FILEDESCRIPTORW { dwFlags: (FD_ATTRIBUTES.0 | FD_WRITESTIME.0 | if *size > 0 { FD_FILESIZE.0 } else { 0 }) as u32, dwFileAttributes: *attrs, nFileSizeLow: *size as u32, ..Default::default() };
                f.ftLastWriteTime = FILETIME { dwLowDateTime: TIME as u32, dwHighDateTime: (TIME >> 32) as u32 };
                let mut wide = [0u16; 260];
                name.encode_utf16().enumerate().for_each(|(i, c)| wide[i] = c);
                f.cFileName = wide;
                b.extend_from_slice(unsafe { std::slice::from_raw_parts(&f as *const _ as *const u8, std::mem::size_of_val(&f)) });
            }
            b
        }
    }

    unsafe fn stream(b: &[u8]) -> STGMEDIUM {
        let s = SHCreateMemStream(Some(b)).unwrap();
        // Programs often leave it at the end of what they wrote.
        s.Seek(0, STREAM_SEEK_END, None).unwrap();
        STGMEDIUM { tymed: TYMED_ISTREAM.0 as u32, u: STGMEDIUM_0 { pstm: ManuallyDrop::new(Some(s)) }, pUnkForRelease: Default::default() }
    }
    unsafe fn memory(b: &[u8]) -> STGMEDIUM {
        STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: super::super::data::global(b).unwrap() }, pUnkForRelease: Default::default() }
    }

    impl IDataObject_Impl for Mail_Impl {
        fn GetData(&self, f: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
            unsafe {
                let f = &*f;
                let wants = |t: TYMED| f.tymed & t.0 as u32 != 0;
                if f.cfFormat == format(w!("FileGroupDescriptorW")) && wants(TYMED_HGLOBAL) {
                    return Ok(memory(&self.list()));
                }
                if f.cfFormat == format(w!("ZoneIdentifier")) && wants(TYMED_HGLOBAL) {
                    return Ok(memory(&3u32.to_le_bytes()));
                }
                if f.cfFormat != format(w!("FileContents")) {
                    return Err(DV_E_FORMATETC.into());
                }
                match f.lindex {
                    1 if wants(TYMED_ISTREAM) && self.broken => Ok(STGMEDIUM { tymed: TYMED_ISTREAM.0 as u32, u: STGMEDIUM_0 { pstm: ManuallyDrop::new(Some(Broken(Cell::new(0)).into())) }, pUnkForRelease: Default::default() }),
                    1 if wants(TYMED_ISTREAM) => Ok(stream(&film())),
                    // Longer than the file is, as memory often is.
                    2..=6 if wants(TYMED_HGLOBAL) => Ok(memory(&[format!("text{}", f.lindex).as_bytes(), &[0; 40]].concat())),
                    7 if wants(TYMED_ISTORAGE) => {
                        let bytes = CreateILockBytesOnHGlobal(None, true)?;
                        let s = StgCreateDocfileOnILockBytes(&bytes, STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE, 0)?;
                        let inner = s.CreateStream(w!("Subject"), STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE, 0, 0)?;
                        inner.Write(b"hello".as_ptr() as *const _, 5, None).ok()?;
                        drop(inner);
                        Ok(STGMEDIUM { tymed: TYMED_ISTORAGE.0 as u32, u: STGMEDIUM_0 { pstg: ManuallyDrop::new(Some(s)) }, pUnkForRelease: Default::default() })
                    }
                    _ => Err(DV_E_TYMED.into()),
                }
            }
        }
        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT {
            if unsafe { &*f }.cfFormat == format(w!("FileGroupDescriptorW")) { S_OK } else { DV_E_FORMATETC }
        }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }
        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn EnumFormatEtc(&self, _: u32) -> windows::core::Result<IEnumFORMATETC> {
            Err(E_NOTIMPL.into())
        }
        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> windows::core::Result<u32> {
            Err(E_NOTIMPL.into())
        }
        fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
            Err(E_NOTIMPL.into())
        }
    }
    impl IDataObjectAsyncCapability_Impl for Mail_Impl {
        fn SetAsyncMode(&self, _: BOOL) -> windows::core::Result<()> {
            Ok(())
        }
        fn GetAsyncMode(&self) -> windows::core::Result<BOOL> {
            Ok(self.waits.into())
        }
        fn StartOperation(&self, _: Ref<IBindCtx>) -> windows::core::Result<()> {
            self.said.set((true, false, 0));
            Ok(())
        }
        fn InOperation(&self) -> windows::core::Result<BOOL> {
            Ok((self.said.get().0 && !self.said.get().1).into())
        }
        fn EndOperation(&self, _: HRESULT, _: Ref<IBindCtx>, effect: u32) -> windows::core::Result<()> {
            self.said.set((true, true, effect));
            Ok(())
        }
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(std::format!("sift-loose-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Lets another thread take things from this one, which has to answer in the meantime.
    fn save_there(l: Loose, to: &Path, stop_at: u64) -> Saved {
        let to = to.to_path_buf();
        let t = std::thread::spawn(move || {
            let seen = Cell::new(0);
            l.save(&to, &|| seen.get() >= stop_at, &mut |p, _| seen.set(p.bytes))
        });
        while !t.is_finished() {
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        t.join().unwrap()
    }

    fn check(dir: &Path, r: &Saved) {
        let text = |p: &str| std::fs::read_to_string(dir.join(p)).unwrap_or_else(|e| panic!("{p}: {e}"));
        assert_eq!(std::fs::read(dir.join("Trip\\Day 1\\film.bin")).unwrap(), film());
        // What was there keeps its name, and so does each of two files with the same one.
        assert_eq!([text("Trip\\note.txt"), text("same.txt"), text("same (2).txt"), text("up.txt"), text("hosts")], ["text2", "text3", "text4", "text5", "text6"]);
        assert_eq!(r.made.iter().map(|p| p.strip_prefix(dir).unwrap().to_str().unwrap()).collect::<Vec<_>>(), ["Trip", "same.txt", "same (2).txt", "up.txt", "hosts", "Hello.msg"]);
        assert_eq!(r.failed.len(), 1);
        assert_eq!(r.failed[0].0, Path::new("gone.txt"));
        assert!(!dir.join("gone.txt").exists() && !r.stopped);
        let time = std::fs::metadata(dir.join("up.txt")).unwrap().modified().unwrap();
        assert_eq!(Some(time), since_1601(TIME));
        assert!(std::fs::read_to_string(dir.join("up.txt:Zone.Identifier")).unwrap().contains("ZoneId=3"));
        // The mail is a storage with its streams.
        unsafe {
            let s = StgOpenStorage(Wide::new(dir.join("Hello.msg").as_os_str()).ptr(), None, STGM_READ | STGM_SHARE_EXCLUSIVE, None, 0).unwrap();
            let inner = s.OpenStream(w!("Subject"), None, STGM_READ | STGM_SHARE_EXCLUSIVE, 0).unwrap();
            let mut b = [0u8; 9];
            let mut n = 0;
            let _ = inner.Read(b.as_mut_ptr() as *mut _, 9, Some(&mut n));
            assert_eq!(&b[..n as usize], b"hello");
        }
    }

    #[test]
    fn mail_name_taken_during_drop() {
        let _ole = Ole::new();
        let dir = folder("mail-name");
        let d: IDataObject = Mail { waits: true, said: Default::default(), broken: false }.into();
        let l = Loose::dropped(&d).unwrap();
        let mail = dir.join("Hello.msg");
        let r = l.save(&dir, &|| false, &mut |_, path| {
            if path == Path::new("Hello.msg") {
                File::create_new(&mail).unwrap().write_all(b"mine").unwrap();
            }
        });
        assert_eq!(std::fs::metadata(&mail).unwrap().len(), 4);
        assert!(r.failed.iter().any(|(p, _)| p == Path::new("Hello.msg")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_program_that_waits_is_asked_later() {
        let _ole = Ole::new();
        let dir = folder("later");
        let said = Rc::new(Cell::default());
        let d: IDataObject = Mail { waits: true, said: said.clone(), broken: false }.into();
        let l = Loose::dropped(&d).unwrap();
        assert!(matches!(&*l.from, Source::Program(..)));
        assert_eq!(said.get(), (true, false, 0));
        assert_eq!(l.names().len(), 6);
        let r = save_there(l, &dir, u64::MAX);
        check(&dir, &r);
        assert_eq!(said.get(), (true, true, DROPEFFECT_COPY.0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn everything_else_is_taken_at_once() {
        let _ole = Ole::new();
        let dir = folder("at-once");
        let d: IDataObject = Mail { waits: false, said: Default::default(), broken: false }.into();
        let l = Loose::dropped(&d).unwrap();
        drop(d);
        let Source::Copies(copies) = &*l.from else { panic!("copies") };
        let copies = copies.clone();
        assert!(copies.join("1").exists() && !copies.join("8").exists());
        let r = l.save(&dir, &|| false, &mut |_, _| {});
        check(&dir, &r);
        let gone = || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            !copies.exists()
        };
        assert!((0..60).any(|_| gone()), "they are removed in the background");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stopping_and_breaking_off_leave_no_half_files() {
        let _ole = Ole::new();
        let dir = folder("halves");
        let said = Rc::new(Cell::default());
        let d: IDataObject = Mail { waits: true, said: said.clone(), broken: true }.into();
        let r = save_there(Loose::dropped(&d).unwrap(), &dir, u64::MAX);
        assert_eq!(r.failed.iter().map(|f| f.0.to_str().unwrap()).collect::<Vec<_>>(), ["Trip\\Day 1\\film.bin", "gone.txt"]);
        assert!(!dir.join("Trip\\Day 1\\film.bin").exists() && dir.join("Trip\\note.txt").exists());

        let files: Vec<(&str, Vec<u8>)> = vec![("one.bin", film()), ("two.bin", film())];
        let l = Loose::memory(&files.iter().map(|f| (f.0, &f.1[..])).collect::<Vec<_>>());
        let n = Cell::new(0);
        let r = l.save(&dir, &|| n.get() > FILM as u64 / 2, &mut |p, _| n.set(p.bytes.max(if p.files == 1 { u64::MAX } else { 0 })));
        assert!(r.stopped && r.failed.is_empty());
        assert!(dir.join("one.bin").exists() && !dir.join("two.bin").exists(), "{:?}", r.made);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The same as dragging something out of a ZIP that Explorer has open.
    #[test]
    fn takes_folders_out_of_explorers_zip_window() {
        let _ole = Ole::new();
        let dir = folder("explorer");
        std::fs::create_dir_all(dir.join("Set\\deep")).unwrap();
        std::fs::write(dir.join("Set\\a.txt"), "first").unwrap();
        std::fs::write(dir.join("Set\\deep\\b.bin"), film()).unwrap();
        let ctl = archive::Control { cancel: &Default::default(), progress: &|_, _, _| {} };
        archive::create(&dir.join("x.zip"), &[dir.join("Set")], archive::Format::Zip, archive::Level::Normal, None, &ctl).unwrap();
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(Wide::new(dir.join("x.zip\\Set").as_os_str()).ptr().0), None).unwrap();
            let d: IDataObject = item.BindToHandler(None, &BHID_DataObject).unwrap();
            let l = Loose::dropped(&d).expect("files");
            drop(d);
            let out = dir.join("out");
            std::fs::create_dir(&out).unwrap();
            let r = if matches!(&*l.from, Source::Program(..)) { save_there(l, &out, u64::MAX) } else { l.save(&out, &|| false, &mut |_, _| {}) };
            assert_eq!(r.failed.len(), 0, "{:?}", r.failed);
            assert_eq!(r.made, [out.join("Set")]);
            assert_eq!(std::fs::read_to_string(out.join("Set\\a.txt")).unwrap(), "first");
            assert_eq!(std::fs::read(out.join("Set\\deep\\b.bin")).unwrap(), film());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_stay_below() {
        let is = |n: &str, to: Option<&str>| assert_eq!(below(n), to.map(PathBuf::from), "{n}");
        is("a\\b/c.txt", Some("a\\b\\c.txt"));
        is("..\\..\\x", Some("x"));
        is("\\\\server\\share\\x.txt", Some("x.txt"));
        is("C:x.txt", Some("Cx.txt"));
        is("NUL", Some("_NUL"));
        is(" . / .. ", None);
        is("", None);
    }
}
