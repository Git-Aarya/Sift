//! Every archive that isn't a ZIP goes through the library that comes with Windows for this. It is
//! the one behind Explorer's own archive folders and `tar.exe`, and reads 7z, RAR, ISO, CAB, TAR
//! and more.
//!
//! It never gets to choose where something goes: it only hands out names and contents, and the
//! names are made safe before anything is created. As it is a large program that reads files from
//! strangers, it should only be used in a process that may crash.

use super::*;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{s, w, PCSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

type Ptr = *mut c_void;

/// What an archive can be, and how it can be compressed. There are functions that allow everything,
/// but that would include kinds for which the library starts other programs, and lists of files that
/// make it open whatever they name, even on the network.
const KINDS: [PCSTR; 20] = [
    s!("archive_read_support_format_7zip"),
    s!("archive_read_support_format_ar"),
    s!("archive_read_support_format_cab"),
    s!("archive_read_support_format_cpio"),
    s!("archive_read_support_format_empty"),
    s!("archive_read_support_format_iso9660"),
    s!("archive_read_support_format_lha"),
    s!("archive_read_support_format_rar"),
    s!("archive_read_support_format_rar5"),
    s!("archive_read_support_format_tar"),
    s!("archive_read_support_format_zip"),
    s!("archive_read_support_filter_bzip2"),
    s!("archive_read_support_filter_compress"),
    s!("archive_read_support_filter_gzip"),
    s!("archive_read_support_filter_lz4"),
    s!("archive_read_support_filter_lzip"),
    s!("archive_read_support_filter_lzma"),
    s!("archive_read_support_filter_rpm"),
    s!("archive_read_support_filter_xz"),
    s!("archive_read_support_filter_zstd"),
];
macro_rules! library {
    ($($field:ident $name:literal ($($arg:ty),*) -> $ret:ty;)*) => {
        struct Library {
            kinds: Vec<unsafe extern "C" fn(Ptr) -> i32>,
            $($field: unsafe extern "C" fn($($arg),*) -> $ret),*
        }
        impl Library {
            fn load() -> Option<Library> {
                unsafe {
                    let dll = LoadLibraryExW(w!("archiveint.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
                    // An older one may not have all of these.
                    let kinds = KINDS.iter().filter_map(|k| GetProcAddress(dll, *k));
                    Some(Library {
                        kinds: kinds.map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "C" fn(Ptr) -> i32>(f)).collect(),
                        $($field: {
                            let f = GetProcAddress(dll, PCSTR(concat!($name, "\0").as_ptr()))?;
                            std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "C" fn($($arg),*) -> $ret>(f)
                        }),*
                    })
                }
            }
        }
    };
}
library! {
    read_new "archive_read_new" () -> Ptr;
    read_raw "archive_read_support_format_raw" (Ptr) -> i32;
    read_option "archive_read_set_format_option" (Ptr, PCSTR, PCSTR, PCSTR) -> i32;
    read_open "archive_read_open_filename_w" (Ptr, *const u16, usize) -> i32;
    read_next "archive_read_next_header" (Ptr, *mut Ptr) -> i32;
    read_block "archive_read_data_block" (Ptr, *mut *const u8, *mut usize, *mut i64) -> i32;
    read_free "archive_read_free" (Ptr) -> i32;
    format "archive_format" (Ptr) -> i32;
    packing "archive_filter_code" (Ptr, i32) -> i32;
    position "archive_filter_bytes" (Ptr, i32) -> i64;
    wrong "archive_error_string" (Ptr) -> *const c_char;
    entry_path "archive_entry_pathname_w" (Ptr) -> *const u16;
    entry_raw_path "archive_entry_pathname" (Ptr) -> *const c_char;
    entry_twin "archive_entry_hardlink_w" (Ptr) -> *const u16;
    entry_type "archive_entry_filetype" (Ptr) -> u16;
    entry_size "archive_entry_size" (Ptr) -> i64;
    entry_time "archive_entry_mtime" (Ptr) -> i64;
    write_new "archive_write_new" () -> Ptr;
    write_format "archive_write_set_format" (Ptr, i32) -> i32;
    write_filter "archive_write_add_filter" (Ptr, i32) -> i32;
    write_options "archive_write_set_options" (Ptr, *const c_char) -> i32;
    write_ending "archive_write_set_bytes_in_last_block" (Ptr, i32) -> i32;
    write_open "archive_write_open" (Ptr, *mut c_void, *const c_void, unsafe extern "C" fn(Ptr, *mut c_void, *const u8, usize) -> isize, *const c_void) -> i32;
    write_header "archive_write_header" (Ptr, Ptr) -> i32;
    write_data "archive_write_data" (Ptr, *const u8, usize) -> isize;
    write_close "archive_write_close" (Ptr) -> i32;
    write_free "archive_write_free" (Ptr) -> i32;
    entry_new "archive_entry_new2" (Ptr) -> Ptr;
    entry_clear "archive_entry_clear" (Ptr) -> Ptr;
    entry_free "archive_entry_free" (Ptr) -> ();
    set_path "archive_entry_copy_pathname_w" (Ptr, *const u16) -> ();
    set_mode "archive_entry_set_mode" (Ptr, u16) -> ();
    set_size "archive_entry_set_size" (Ptr, i64) -> ();
    set_time "archive_entry_set_mtime" (Ptr, i64, i32) -> ();
}
fn library() -> Result<&'static Library> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    LIBRARY.get_or_init(Library::load).as_ref().ok_or_else(|| Error::Unreadable("This kind of archive needs a newer version of Windows. ZIP files work everywhere.".into()))
}

// What its functions answer.
const DONE: i32 = 1;
const OK: i32 = 0;
const AGAIN: i32 = -10;
const WARNING: i32 = -20;
const EMPTY: i32 = 0x60000;
const RAW: i32 = 0x90000;

unsafe fn text(p: *const u16) -> Option<String> {
    (!p.is_null()).then(|| {
        let n = (0..).take_while(|i| *p.add(*i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    })
}

struct Reader {
    lib: &'static Library,
    a: Ptr,
    /// The file it reads. Something that is only compressed has its name.
    path: PathBuf,
    /// Where the last file that was read to its end does end.
    end: u64,
}
impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { (self.lib.read_free)(self.a) };
    }
}
/// One file or folder, as the archive has it.
struct Head {
    /// Empty for the top folder itself.
    path: String,
    is_dir: bool,
    /// Leads somewhere else. That only makes sense where the archive was made.
    link: bool,
    /// Another name for a file that came before.
    twin: Option<String>,
    size: Option<u64>,
    modified: i64,
}
impl Reader {
    fn open(path: &Path) -> Result<Reader> {
        let lib = library()?;
        let a = unsafe { (lib.read_new)() };
        if a.is_null() {
            return Err(bad());
        }
        let r = Reader { lib, a, path: path.into(), end: 0 };
        unsafe {
            lib.kinds.iter().for_each(|k| {
                k(a);
            });
            // "notes.txt.gz" is a compressed file and no archive. It looks like one with a file in it.
            if path.extension().is_some_and(|e| ["gz", "xz", "zst", "bz2", "lzma", "z", "lz4", "lz"].iter().any(|x| e.eq_ignore_ascii_case(x))) {
                (lib.read_raw)(a);
            }
            // Names from Linux and Macs, where nobody writes down how they are encoded.
            (lib.read_option)(a, s!("tar"), s!("hdrcharset"), s!("UTF-8"));
            // The usual errors, instead of the ones this library makes up.
            File::open(path)?;
            if (lib.read_open)(a, long(path).as_ptr(), 1 << 17) != OK {
                return Err(r.wrong());
            }
        }
        Ok(r)
    }
    /// What went wrong. There is a function that knows whether there is a password, but it never
    /// comes back when the file was no archive at all.
    fn wrong(&self) -> Error {
        let said = unsafe { (self.lib.wrong)(self.a) };
        let said = if said.is_null() { String::new() } else { unsafe { CStr::from_ptr(said) }.to_string_lossy().to_lowercase() };
        let has = |words: &[&str]| words.iter().any(|w| said.contains(w));
        if has(&["encrypt", "crypto", "passphrase", "password"]) {
            return Error::Unreadable("Archives of this kind can\u{2019}t be opened here when they have a password. Only ZIP files can.".into());
        }
        if has(&["multivolume", "multi-volume", "multi volume"]) {
            return Error::Unreadable("This archive is in several parts. Only archives in one piece can be opened.".into());
        }
        bad()
    }
    fn next(&mut self) -> Result<Option<Head>> {
        let mut entry = std::ptr::null_mut();
        for _ in 0..100 {
            match unsafe { (self.lib.read_next)(self.a, &mut entry) } {
                DONE if unsafe { (self.lib.format)(self.a) } & 0xff0000 == EMPTY => return Err(bad()),
                DONE => return Ok(None),
                AGAIN => continue,
                // Anything at all could be a compressed file. It only is one when it is compressed.
                OK | WARNING if unsafe { (self.lib.format)(self.a) } == RAW && !self.packed() => return Err(bad()),
                OK | WARNING => return self.head(entry).map(Some),
                _ => return Err(self.wrong()),
            }
        }
        Err(bad())
    }
    fn head(&self, e: Ptr) -> Result<Head> {
        unsafe {
            let raw = (self.lib.format)(self.a) == RAW;
            let name = if raw {
                self.path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
            } else {
                text((self.lib.entry_path)(e)).unwrap_or_else(|| {
                    let p = (self.lib.entry_raw_path)(e);
                    if p.is_null() { String::new() } else { zip::name(CStr::from_ptr(p).to_bytes(), false) }
                })
            };
            let kind = (self.lib.entry_type)(e) & 0o170000;
            let twin = text((self.lib.entry_twin)(e)).map(|t| clean(&t)).transpose()?;
            Ok(Head {
                path: clean(&name)?,
                is_dir: kind == 0o040000,
                link: twin.is_none() && !matches!(kind, 0 | 0o040000 | 0o100000),
                twin,
                size: (!raw).then(|| (self.lib.entry_size)(e).max(0) as u64),
                modified: (self.lib.entry_time)(e),
            })
        }
    }
    /// The next piece of the file, and where in the file it goes.
    fn block(&mut self) -> Result<Option<(u64, &[u8])>> {
        let (mut p, mut n, mut at) = (std::ptr::null(), 0, 0);
        for _ in 0..100 {
            match unsafe { (self.lib.read_block)(self.a, &mut p, &mut n, &mut at) } {
                DONE => {
                    self.end = at.max(0) as u64;
                    return Ok(None);
                }
                AGAIN => continue,
                OK | WARNING if n == 0 || p.is_null() => continue,
                OK | WARNING => return Ok(Some((at.max(0) as u64, unsafe { std::slice::from_raw_parts(p, n) }))),
                _ => return Err(self.wrong()),
            }
        }
        Err(bad())
    }
    /// Whether everything is compressed as one, so that nothing is known before all of it is read.
    fn packed(&self) -> bool {
        unsafe { (self.lib.packing)(self.a, 0) != 0 }
    }
    /// How large it is once it is unpacked, for something that doesn't say. A small file can hold
    /// an endless one, so this gives up at some point.
    fn measure(&mut self, ctl: &Control) -> Result<u64> {
        let mut size = 0;
        while let Some((at, b)) = self.block()? {
            size = size.max(at + b.len() as u64);
            if size > 1 << 30 {
                return Ok(0);
            }
            ctl.check()?
        }
        Ok(size)
    }
}

/// What is in an archive. `place` says for each entry where in the archive its contents are,
/// counting everything that is in there.
#[derive(Default)]
pub struct Contents {
    pub entries: Vec<Entry>,
    pub place: Vec<usize>,
    pub links: usize,
}
/// How much memory the names in an archive may take.
const NAMES: usize = 256 << 20;

pub fn list(path: &Path, ctl: &Control) -> Result<Contents> {
    let mut r = Reader::open(path)?;
    let mut all = Contents::default();
    let mut known: HashMap<String, usize> = HashMap::new();
    let mut budget = NAMES;
    for place in 0.. {
        ctl.check()?;
        let Some(h) = r.next()? else { break };
        if h.path.is_empty() {
            continue;
        }
        if h.link {
            all.links += 1;
            continue;
        }
        budget = budget.checked_sub(h.path.len() * 2 + 128).ok_or_else(bad)?;
        let mut e = Entry { path: h.path, is_dir: h.is_dir, size: h.size.unwrap_or(0), modified: h.modified.max(0), ..Default::default() };
        let mut from = place;
        if let Some(twin) = h.twin {
            let Some(&i) = known.get(&twin) else {
                all.links += 1;
                continue;
            };
            (from, e.size) = (all.place[i], all.entries[i].size)
        }
        if h.size.is_none() && fs::metadata(path)?.len() < 64 << 20 {
            e.size = r.measure(ctl)?
        }
        // A file that is in there twice was changed later on.
        match known.get(&e.path) {
            Some(&i) => (all.entries[i], all.place[i]) = (e, from),
            None => {
                known.insert(e.path.clone(), all.entries.len());
                all.entries.push(e);
                all.place.push(from)
            }
        }
    }
    Ok(all)
}

/// Files up to this size are unpacked in memory and written by several threads at once, because
/// making a file takes longer than unpacking a small one.
const SMALL: usize = 256 << 10;
struct Hands<'a> {
    tx: SyncSender<(PathBuf, i64, Arc<Vec<u8>>)>,
    /// Something went wrong with one of the files.
    stop: &'a AtomicBool,
    mark: Option<&'a [u8]>,
}
fn with_hands<T>(mark: Option<&[u8]>, run: impl FnOnce(&Hands) -> Result<T>) -> Result<T> {
    let (tx, rx) = sync_channel::<(PathBuf, i64, Arc<Vec<u8>>)>(64);
    let rx = Mutex::new(rx);
    let wrong: Mutex<Option<Error>> = Mutex::new(None);
    let stop = AtomicBool::new(false);
    let r = thread::scope(|scope| {
        for _ in 0..workers() {
            scope.spawn(|| loop {
                let Ok((to, modified, data)) = rx.lock().unwrap_or_else(|e| e.into_inner()).recv() else { break };
                if stop.load(Ordering::Relaxed) {
                    continue;
                }
                let made = File::create_new(&to).map_err(Error::from).and_then(|mut f| {
                    f.write_all(&data)?;
                    finish(f, &to, modified, mark)
                });
                if let Err(e) = made {
                    stop.store(true, Ordering::Relaxed);
                    wrong.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(e);
                }
            });
        }
        run(&Hands { tx, stop: &stop, mark })
    });
    match wrong.into_inner().unwrap_or_else(|e| e.into_inner()) {
        Some(e) => Err(e),
        None => r,
    }
}
impl Reader {
    /// Writes the file that is next to all of these places. `room` is for when everything is
    /// unpacked in one go: then nobody has checked yet whether there is enough space, and it is
    /// only known how much of the archive has been read.
    fn unpack(&mut self, h: &Head, outputs: &[Output], hands: &Hands, meter: &Meter, room: Option<u64>) -> Result<()> {
        let first = outputs.first().ok_or_else(bad)?;
        let mut held: Vec<u8> = vec![];
        let mut file: Option<File> = None;
        let mut done = 0u64;
        while let Some((at, b)) = self.block()? {
            let n = b.len() as u64;
            let end = at.checked_add(n).ok_or_else(bad)?;
            if at < done || h.size.is_some_and(|l| end > l) {
                return Err(bad());
            }
            if room.is_some_and(|r| end > r) {
                return Err(Error::DiskFull);
            }
            if file.is_none() && end > SMALL as u64 {
                let mut f = File::create_new(&first.path)?;
                f.write_all(&held)?;
                held = vec![];
                file = Some(f)
            }
            match &mut file {
                Some(f) => {
                    if at > done {
                        f.seek(SeekFrom::Start(at))?;
                    }
                    f.write_all(b)?
                }
                None => {
                    // What was left out is empty.
                    held.resize(at as usize, 0);
                    held.extend(b)
                }
            }
            done = end;
            if room.is_some() { meter.at(unsafe { (self.lib.position)(self.a, -1) }.max(0) as u64, &h.path)? } else { meter.step(n, &h.path)? }
        }
        if h.size.is_some_and(|l| l != self.end.max(done)) {
            return Err(bad());
        }
        // The end of it may be empty too.
        if self.end > done {
            match &mut file {
                Some(f) => f.set_len(self.end)?,
                None if self.end <= SMALL as u64 => held.resize(self.end as usize, 0),
                None => {
                    let mut f = File::create_new(&first.path)?;
                    f.write_all(&held)?;
                    f.set_len(self.end)?;
                    file = Some(f)
                }
            }
        }
        match file {
            Some(f) => {
                finish(f, &first.path, first.modified, hands.mark)?;
                for o in &outputs[1..] {
                    fs::copy(&first.path, &o.path)?;
                }
            }
            None => {
                let data = Arc::new(held);
                for o in outputs {
                    let _ = hands.tx.send((o.path.clone(), o.modified, data.clone()));
                }
            }
        }
        Ok(())
    }
}

/// Unpacks files in one go through the archive. `wanted` has the paths to make for each place.
pub fn extract(path: &Path, wanted: &HashMap<usize, Vec<Output>>, mark: Option<&[u8]>, meter: &Meter) -> Result<()> {
    let mut r = Reader::open(path)?;
    with_hands(mark, |hands| {
        let mut missing = wanted.len();
        let mut place = 0;
        while missing > 0 && !hands.stop.load(Ordering::Relaxed) {
            meter.ctl.check()?;
            let Some(h) = r.next()? else { return Err(bad()) };
            place += 1;
            if let Some(outputs) = wanted.get(&(place - 1)) {
                missing -= 1;
                r.unpack(&h, outputs, hands, meter, None)?
            }
        }
        Ok(())
    })
}

/// Unpacks everything into this empty folder without a look at what is in there first. That would
/// mean to unpack it twice when it is compressed as one. Returns how many links were left out, or
/// nothing if this isn't the way for it. Then the folder may have some of it already.
pub fn pour(path: &Path, tree: &Path, free: u64, mark: Option<&[u8]>, ctl: &Control) -> Result<Option<usize>> {
    let mut r = Reader::open(path)?;
    if !r.packed() {
        return Ok(None);
    }
    let meter = Meter { ctl, done: AtomicU64::new(0), total: fs::metadata(path)?.len() };
    // Every name that is taken, and whether that is a folder.
    let mut taken: HashMap<String, bool> = HashMap::new();
    let mut folders: Vec<(PathBuf, i64)> = vec![];
    // A second name for a file gets a copy of it.
    let mut twins: Vec<(PathBuf, Output)> = vec![];
    let mut files: HashMap<String, u64> = HashMap::new();
    let mut links = 0;
    let mut used = 0u64;
    let mut budget = NAMES;
    let poured = with_hands(mark, |hands| {
        while let Some(h) = r.next()? {
            ctl.check()?;
            budget = budget.checked_sub(h.path.len() * 2 + 128).ok_or_else(bad)?;
            if h.link {
                links += 1
            }
            if h.link || h.path.is_empty() {
                continue;
            }
            let ends = h.path.match_indices('/').map(|(i, _)| i).chain(h.is_dir.then_some(h.path.len()));
            for i in ends {
                match taken.get(&key(&h.path[..i])) {
                    Some(true) => {}
                    Some(false) => return Ok(false),
                    None => {
                        fs::create_dir(tree.join(&h.path[..i]))?;
                        taken.insert(key(&h.path[..i]), true);
                    }
                }
            }
            let to = tree.join(&h.path);
            if h.is_dir {
                folders.push((to, h.modified));
                continue;
            }
            let size = match &h.twin {
                Some(t) => files.get(t).copied(),
                None => Some(h.size.unwrap_or(0)),
            };
            let Some(size) = size else {
                links += 1;
                continue;
            };
            if taken.insert(key(&h.path), false).is_some() {
                return Ok(false);
            }
            used = used.saturating_add(size);
            if used > free {
                return Err(Error::DiskFull);
            }
            files.insert(h.path.clone(), size);
            let output = Output { path: to, modified: h.modified };
            match &h.twin {
                Some(t) => twins.push((tree.join(t), output)),
                None => r.unpack(&h, &[output], hands, &meter, Some(free - used + size))?,
            }
            if hands.stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
        }
        Ok(true)
    })?;
    if !poured {
        return Ok(None);
    }
    for (from, to) in twins {
        ctl.check()?;
        fs::copy(&from, &to.path)?;
        if let Ok(f) = File::options().write(true).open(&to.path) {
            let _ = stamp(&f, to.modified);
        }
    }
    for (f, t) in folders.iter().rev() {
        stamp_folder(f, *t)
    }
    Ok(Some(links))
}

struct Writer<'a> {
    lib: &'static Library,
    a: Ptr,
    entry: Ptr,
    /// Where it all goes, and what went wrong there.
    out: Box<Out<'a>>,
}
impl Drop for Writer<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.lib.write_free)(self.a);
            if !self.entry.is_null() {
                (self.lib.entry_free)(self.entry)
            }
        }
    }
}
type Out<'a> = (&'a mut dyn FnMut(&[u8]) -> Result<()>, Option<Error>);
unsafe extern "C" fn store(_: Ptr, out: *mut c_void, data: *const u8, n: usize) -> isize {
    let (put, wrong) = &mut *(out as *mut Out);
    // Nothing more after something went wrong, or there would be a hole in it.
    if wrong.is_none() {
        match put(std::slice::from_raw_parts(data, n)) {
            Ok(()) => return n as isize,
            Err(e) => *wrong = Some(e),
        }
    }
    -1
}
impl<'a> Writer<'a> {
    fn new(format: i32, filter: i32, options: &str, put: &'a mut dyn FnMut(&[u8]) -> Result<()>) -> Result<Writer<'a>> {
        let lib = library()?;
        let mut w = Writer { lib, a: unsafe { (lib.write_new)() }, entry: std::ptr::null_mut(), out: Box::new((put, None)) };
        if w.a.is_null() {
            return Err(bad());
        }
        let to: *mut Out = &mut *w.out;
        unsafe {
            let r = (lib.write_format)(w.a, format);
            w.check(r)?;
            if filter != 0 {
                let r = (lib.write_filter)(w.a, filter);
                w.check(r)?
            }
            // One at a time: an older library may not know all of them, which is no reason to give up.
            for o in options.split(',').filter(|o| !o.is_empty()) {
                (lib.write_options)(w.a, CString::new(o).map_err(|_| bad())?.as_ptr());
            }
            // Nothing at the end to make the size a round number. That is for tapes, and breaks ZSTD.
            (lib.write_ending)(w.a, 1);
            let r = (lib.write_open)(w.a, to as *mut c_void, std::ptr::null(), store, std::ptr::null());
            w.check(r)?;
            w.entry = (lib.entry_new)(w.a)
        }
        Ok(w)
    }
    fn check(&mut self, answer: i32) -> Result<()> {
        if answer == OK || answer == WARNING {
            return Ok(());
        }
        Err(self.out.1.take().unwrap_or_else(|| Error::Io("The archive couldn\u{2019}t be written.".into())))
    }
    fn head(&mut self, e: &Entry) -> Result<()> {
        let lib = self.lib;
        unsafe {
            (lib.entry_clear)(self.entry);
            (lib.set_path)(self.entry, HSTRING::from(&e.path).as_ptr());
            (lib.set_mode)(self.entry, if e.is_dir { 0o040755 } else { 0o100644 });
            (lib.set_size)(self.entry, e.size as i64);
            (lib.set_time)(self.entry, e.modified, 0);
            let r = (lib.write_header)(self.a, self.entry);
            self.check(r)
        }
    }
    fn data(&mut self, mut b: &[u8]) -> Result<()> {
        while !b.is_empty() {
            let n = unsafe { (self.lib.write_data)(self.a, b.as_ptr(), b.len()) };
            if n <= 0 {
                self.check(-30)?
            }
            b = &b[n as usize..]
        }
        Ok(())
    }
    fn close(mut self) -> Result<()> {
        let r = unsafe { (self.lib.write_close)(self.a) };
        self.check(r)
    }
}
/// Compresses this into an XZ file with one block.
pub fn xz(data: &[u8], preset: u32) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 3 + 4096);
    let mut put = |b: &[u8]| {
        out.extend(b);
        Ok(())
    };
    let mut w = Writer::new(RAW, 6, &format!("xz:compression-level={preset}"), &mut put)?;
    w.head(&Entry { path: "x".into(), size: data.len() as u64, ..Default::default() })?;
    w.data(data)?;
    w.close()?;
    Ok(out)
}
/// Makes a TAR file, and compresses it with several threads if it is to be compressed.
pub fn create(dest: &Path, input: &[Source], format: Format, level: Level, ctl: &Control) -> Result<()> {
    let total = input.iter().map(|s| s.entry.size).sum();
    let meter = Meter { ctl, done: AtomicU64::new(0), total };
    let file = File::create_new(dest)?;
    let mut sink: Box<dyn blocks::Sink> = match format {
        Format::TarGz => Box::new(blocks::Gz::new(file, level)?),
        Format::TarXz => Box::new(blocks::XzFile::new(file, level, total)),
        _ => Box::new(blocks::Plain(io::BufWriter::with_capacity(1 << 17, file))),
    };
    let threads = thread::available_parallelism().map_or(2, usize::from).min(4);
    let (filter, options) = match format {
        Format::TarZst => (14, format!("zstd:compression-level={},zstd:threads={threads}", [1, 1, 6, 19][level as usize])),
        _ => (0, String::new()),
    };
    let mut put = |b: &[u8]| sink.put(b);
    let mut w = Writer::new(0x30003, filter, &options, &mut put)?;
    let mut buf = vec![0; 1 << 18];
    for s in input {
        ctl.check()?;
        let e = &s.entry;
        w.head(e)?;
        if e.is_dir {
            continue;
        }
        let mut f = File::open(&s.path).map_err(|e| reading(&s.path, e))?;
        let mut left = e.size;
        while left > 0 {
            let n = f.read(&mut buf[..left.min(1 << 18) as usize]).map_err(|e| reading(&s.path, e))?;
            if n == 0 {
                return Err(changed(&s.path));
            }
            w.data(&buf[..n])?;
            left -= n as u64;
            meter.step(n as u64, &e.path)?
        }
    }
    w.close()?;
    sink.end()?.sync_all()?;
    Ok(())
}
