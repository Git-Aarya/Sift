//! Phones, cameras and music players on a cable, through the drivers that Windows has for them.

use crate::{
    http::io, safe_file_name, secrets, Cancel, Caps, Error, Item, Progress, Provider, Result, Sink,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, UNIX_EPOCH};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Devices::{
    DeviceAndDriverInstallation::*, PortableDevices::GUID_DEVINTERFACE_WPD, Properties::*,
};
use windows::Win32::Foundation::DEVPROPKEY;
use windows::Win32::Storage::FileSystem::MoveFileW;

/// Something that is connected right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phone {
    /// Stays the same each time it is plugged into this PC.
    pub id: String,
    /// What the device calls itself.
    pub name: String,
}

fn interfaces() -> Vec<String> {
    unsafe {
        let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
        for _ in 0..5 {
            let mut n = 0;
            if CM_Get_Device_Interface_List_SizeW(
                &mut n,
                &GUID_DEVINTERFACE_WPD,
                PCWSTR::null(),
                flags,
            ) != CR_SUCCESS
                || !(2..=4_194_304).contains(&n)
            {
                break;
            }
            let mut data = vec![0; n as usize];
            match CM_Get_Device_Interface_ListW(
                &GUID_DEVINTERFACE_WPD,
                PCWSTR::null(),
                &mut data,
                flags,
            ) {
                CR_BUFFER_SMALL => continue,
                CR_SUCCESS => {
                    return data
                        .split(|u| *u == 0)
                        .take_while(|s| !s.is_empty())
                        .filter_map(|s| String::from_utf16(s).ok())
                        .collect()
                }
                _ => break,
            }
        }
    }
    Vec::new()
}

fn friendly(id: &str) -> String {
    let id = HSTRING::from(id);
    let get = |node: Option<u32>, key: &DEVPROPKEY| unsafe {
        let mut buf = [0u16; 2048];
        let mut bytes = std::mem::size_of_val(&buf) as u32;
        let mut kind = DEVPROPTYPE::default();
        let ptr = Some(buf.as_mut_ptr().cast());
        let result = match node {
            None => CM_Get_Device_Interface_PropertyW(&id, key, &mut kind, ptr, &mut bytes, 0),
            Some(n) => CM_Get_DevNode_PropertyW(n, key, &mut kind, ptr, &mut bytes, 0),
        };
        if result != CR_SUCCESS || kind != DEVPROP_TYPE_STRING {
            return None;
        }
        let name =
            String::from_utf16_lossy(&buf[..buf.iter().position(|&v| v == 0).unwrap_or(buf.len())]);
        let name = name.replace(char::is_control, "");
        let name = name.trim();
        (!name.is_empty()).then(|| name.to_owned())
    };
    get(None, &DEVPKEY_DeviceInterface_FriendlyName)
        .or_else(|| {
            let instance = HSTRING::from(get(None, &DEVPKEY_Device_InstanceId)?);
            let mut n = 0;
            if unsafe { CM_Locate_DevNodeW(&mut n, &instance, CM_LOCATE_DEVNODE_NORMAL) }
                != CR_SUCCESS
            {
                return None;
            }
            get(Some(n), &DEVPKEY_Device_FriendlyName)
                .or_else(|| get(Some(n), &DEVPKEY_Device_DeviceDesc))
        })
        .unwrap_or_else(|| "Phone or camera".into())
}

/// Only ask Windows for what it knows already. A locked phone can wait for an answer for minutes.
pub fn list() -> Vec<Phone> {
    let all = interfaces()
        .into_iter()
        .filter(|id| !id.to_ascii_lowercase().contains("wpdbusenum"))
        .map(|id| Phone {
            name: friendly(&id),
            id,
        });
    #[cfg(debug_assertions)]
    let all = all.chain(std::env::var("SIFT_PHONE").ok().map(|dir| Phone {
        id: format!("{PRETEND}{dir}"),
        name: "Pixel 9".into(),
    }));
    all.collect()
}

/// What the name of a folder that stands for a phone starts with.
#[cfg(debug_assertions)]
pub const PRETEND: &str = "folder:";
#[cfg(debug_assertions)]
mod folder;

/// The connection waits until someone opens a folder.
pub fn open(id: &str) -> Arc<dyn Provider> {
    #[cfg(debug_assertions)]
    if let Some(dir) = id.strip_prefix(PRETEND) {
        return Arc::new(folder::Folder(dir.into()));
    }
    let id = id.to_owned();
    Arc::new(Cable::new(move || wpd::Device::open(&id, false)))
}

const LIMIT: usize = 50_000;
const PICTURE: usize = 4 << 20;
fn missing() -> Error {
    Error::NotFound("This item is no longer on the device.".into())
}
fn denied() -> Error {
    Error::Denied("The device doesn't allow this change.".into())
}
fn offline() -> Error {
    Error::Offline("The device can't be reached. Check the cable, and unlock it.".into())
}
fn incomplete() -> Error {
    Error::Other("The file wasn't copied in full.".into())
}
fn waiting<'a, T>(m: &'a Mutex<T>, c: &Cancel) -> Result<MutexGuard<'a, T>> {
    // Another transfer might be waiting for the phone to be unlocked.
    loop {
        c.check()?;
        match m.try_lock() {
            Ok(v) => return Ok(v),
            Err(std::sync::TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                std::thread::sleep(Duration::from_millis(15))
            }
        }
    }
}
fn valid(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.starts_with('-') || safe_file_name(name) != name {
        return Err(Error::Other("Invalid name.".into()));
    }
    Ok(())
}
fn base_caps() -> Caps {
    Caps {
        pictures: true,
        for_good: true,
        search: true,
        ..Default::default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Storage,
    Function,
    Folder,
    File,
}
#[derive(Clone)]
struct Object {
    key: String,
    name: String,
    kind: Kind,
    size: Option<u64>,
    modified: i64,
    hidden: bool,
}
#[derive(Clone)]
struct Entry {
    key: String,
    kind: Kind,
    item: Item,
}
impl Entry {
    fn editable(&self) -> Result<()> {
        if matches!(self.kind, Kind::Function | Kind::Storage) {
            Err(denied())
        } else {
            Ok(())
        }
    }
}

// Cursors and streams stay on the worker that opened them. Only one call at a time reaches the driver.
trait Wire: Send + 'static {
    type Cursor;
    type Input;
    type Output;
    fn caps(&self) -> Caps;
    fn next(
        &mut self,
        parent: &str,
        cursor: &mut Option<Self::Cursor>,
        c: &Cancel,
    ) -> Result<Vec<Object>>;
    fn reader(&mut self, key: &str, picture: bool) -> Result<(Self::Input, usize)>;
    fn read(&mut self, input: &mut Self::Input, buf: &mut [u8]) -> Result<usize>;
    fn writer(
        &mut self,
        parent: &str,
        name: &str,
        size: u64,
        modified: i64,
    ) -> Result<(Self::Output, usize)>;
    fn write(&mut self, out: &mut Self::Output, data: &[u8]) -> Result<usize>;
    fn commit(&mut self, out: &mut Self::Output) -> Result<String>;
    fn abort(&mut self, out: Self::Output);
    fn folder(&mut self, parent: &str, name: &str) -> Result<String>;
    fn rename(&mut self, key: &str, name: &str) -> Result<()>;
    fn delete(&mut self, key: &str, folder: bool) -> Result<()>;
}

#[derive(Default)]
struct Names {
    ids: HashMap<String, usize>,
    taken: HashMap<String, usize>,
}
fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.into()
    } else {
        format!("{parent}/{name}")
    }
}
impl Names {
    fn entry(&mut self, parent: &str, obj: Object) -> Entry {
        let mut part = obj
            .name
            .replace(['\u{1}', '\u{2}'], "_")
            .replace('/', "\u{2}");
        if part.is_empty() {
            part.push('_')
        }
        let count = self.ids.entry(part.clone()).or_default();
        *count += 1;
        if *count > 1 {
            part.push_str(&format!("\u{1}{count}"))
        }
        let base = safe_file_name(&obj.name);
        let mut name = base.clone();
        let folded = base.to_lowercase();
        let dot = base
            .rfind('.')
            .filter(|&i| i > 0 && obj.kind == Kind::File)
            .unwrap_or(base.len());
        let (stem, ext) = base.split_at(dot);
        while self.taken.contains_key(&name.to_lowercase()) {
            let n = self.taken.entry(folded.clone()).or_default();
            *n += 1;
            name = format!("{stem} ({n}){ext}");
        }
        self.taken.insert(name.to_lowercase(), 1);
        Entry {
            key: obj.key,
            kind: obj.kind,
            item: Item {
                id: join(parent, &part),
                name,
                is_dir: obj.kind != Kind::File,
                size: obj.size,
                modified: obj.modified,
                ..Default::default()
            },
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}
struct Session<W> {
    wire: Mutex<W>,
    paths: Mutex<HashMap<String, Entry>>,
    caps: Caps,
}
struct Cable<W: Wire> {
    connect: Box<dyn Fn() -> Result<W> + Send + Sync>,
    current: Mutex<Option<Arc<Session<W>>>>,
    changes: Mutex<()>,
}
impl<W: Wire> Drop for Cable<W> {
    fn drop(&mut self) {
        // Close can wait on a disconnected driver. Never join it from the window.
        if let Some(s) = lock(&self.current).take() {
            let _ = std::thread::Builder::new().spawn(move || drop(s));
        }
    }
}
impl<W: Wire> Cable<W> {
    fn new(connect: impl Fn() -> Result<W> + Send + Sync + 'static) -> Self {
        Self {
            connect: Box::new(connect),
            current: Mutex::new(None),
            changes: Mutex::new(()),
        }
    }
    fn run<T>(&self, c: &Cancel, work: impl FnOnce(&Session<W>) -> Result<T>) -> Result<T> {
        c.check()?;
        let session = {
            let mut now = waiting(&self.current, c)?;
            if now.is_none() {
                let wire = (self.connect)()?;
                *now = Some(Arc::new(Session {
                    caps: wire.caps(),
                    wire: Mutex::new(wire),
                    paths: Mutex::new(HashMap::new()),
                }));
            }
            now.clone().ok_or_else(offline)?
        };
        c.check()?;
        let result = work(&session);
        if matches!(result, Err(Error::Offline(_))) {
            let mut now = lock(&self.current);
            if now.as_ref().is_some_and(|s| Arc::ptr_eq(s, &session)) {
                *now = None
            }
        }
        result
    }
}

impl<W: Wire> Session<W> {
    fn turn<T>(&self, c: &Cancel, f: impl FnOnce(&mut W) -> Result<T>) -> Result<T> {
        c.check()?;
        let mut w = lock(&self.wire);
        c.check()?;
        f(&mut w)
    }
    fn remember(&self, e: &Entry) {
        let mut map = lock(&self.paths);
        if map.len() >= LIMIT {
            map.clear()
        }
        map.insert(e.item.id.clone(), e.clone());
    }
    fn children(
        &self,
        parent: &str,
        key: &str,
        c: &Cancel,
        mut send: impl FnMut(Vec<Entry>) -> Result<()>,
    ) -> Result<()> {
        let mut cursor = None;
        let mut names = Names::default();
        loop {
            let batch = self.turn(c, |w| w.next(key, &mut cursor, c))?;
            c.check()?;
            if batch.is_empty() {
                return Ok(());
            }
            let mut rows = Vec::new();
            for obj in batch {
                if obj.hidden || parent.is_empty() && obj.kind != Kind::Storage {
                    continue;
                }
                let entry = names.entry(parent, obj);
                self.remember(&entry);
                rows.push(entry);
            }
            if !rows.is_empty() {
                send(rows)?
            }
        }
    }
    fn roots(&self, c: &Cancel) -> Result<Vec<Entry>> {
        let mut roots = Vec::new();
        self.children("", "", c, |rows| {
            roots.extend(rows);
            Ok(())
        })?;
        if roots.is_empty() {
            return Err(Error::Offline("Unlock the phone, allow access to its files and choose \u{201c}File transfer\u{201d} instead of charging only.".into()));
        }
        Ok(roots)
    }
    fn resolve(&self, path: &str, c: &Cancel) -> Result<Entry> {
        if path.is_empty() {
            let mut roots = self.roots(c)?;
            return if roots.len() == 1 {
                Ok(roots.remove(0))
            } else {
                Err(denied())
            };
        }
        if let Some(e) = lock(&self.paths).get(path).cloned() {
            return Ok(e);
        }
        let (mut parent, mut key) = (String::new(), String::new());
        let mut found = None;
        for part in path.split('/') {
            let target = join(&parent, part);
            let folded = target.to_lowercase();
            found = None;
            self.children(&parent, &key, c, |batch| {
                for e in batch {
                    if e.item.id == target || found.is_none() && e.item.id.to_lowercase() == folded
                    {
                        found = Some(e)
                    }
                }
                Ok(())
            })?;
            let e = found.as_ref().ok_or_else(missing)?;
            parent = e.item.id.clone();
            key = e.key.clone();
        }
        found.ok_or_else(missing)
    }
    fn lookup<T>(
        &self,
        path: &str,
        c: &Cancel,
        mut f: impl FnMut(&Entry) -> Result<T>,
    ) -> Result<T> {
        let e = self.resolve(path, c)?;
        match f(&e) {
            Err(Error::NotFound(_)) => {
                lock(&self.paths).clear();
                f(&self.resolve(path, c)?)
            }
            r => r,
        }
    }
    fn available(&self, parent: &Entry, name: &str, skip: Option<&str>, c: &Cancel) -> Result<()> {
        if !parent.item.is_dir {
            return Err(denied());
        }
        // Hidden files don't appear in a listing but can still have the requested name.
        let folded = name.to_lowercase();
        let mut cursor = None;
        let mut names = Names::default();
        loop {
            let rows = self.turn(c, |w| w.next(&parent.key, &mut cursor, c))?;
            c.check()?;
            if rows.is_empty() {
                return Ok(());
            }
            for obj in rows {
                let same = Some(obj.key.as_str()) == skip;
                let taken = obj.name.to_lowercase() == folded;
                let shown = !obj.hidden
                    && names.entry(&parent.item.id, obj).item.name.to_lowercase() == folded;
                if !same && (taken || shown) {
                    return Err(Error::Denied(
                        "There is something with this name on the device already.".into(),
                    ));
                }
            }
        }
    }
}

struct Meter<'a> {
    report: Progress<'a>,
    last: Option<Instant>,
    size: Option<u64>,
}
impl Meter<'_> {
    fn step(&mut self, n: u64) {
        if self
            .last
            .is_none_or(|last| last.elapsed() >= Duration::from_millis(50))
            || self.size == Some(n)
        {
            (self.report)(n, self.size);
            self.last = Some(Instant::now());
        }
    }
}
fn time(seconds: i64) -> Option<std::time::SystemTime> {
    let d = Duration::from_secs(seconds.unsigned_abs());
    if seconds < 0 {
        UNIX_EPOCH.checked_sub(d)
    } else {
        UNIX_EPOCH.checked_add(d)
    }
}
impl<W: Wire> Session<W> {
    fn receive(
        &self,
        item: &Item,
        picture: bool,
        c: &Cancel,
        mut take: impl FnMut(&[u8], u64, Option<u64>) -> Result<()>,
    ) -> Result<i64> {
        if item.id.is_empty() {
            return Err(denied());
        }
        let (e, (mut input, best)) = self.lookup(&item.id, c, |e| {
            if e.item.is_dir {
                return Err(denied());
            }
            Ok((e.item.clone(), self.turn(c, |w| w.reader(&e.key, picture))?))
        })?;
        let mut buf = vec![0; best.clamp(64 << 10, PICTURE)];
        let size = if picture { None } else { e.size.or(item.size) };
        let mut done = 0;
        loop {
            let n = self.turn(c, |w| w.read(&mut input, &mut buf))?;
            c.check()?;
            if n == 0 {
                break;
            }
            done += n as u64;
            if n > buf.len() || size.is_some_and(|s| done > s) {
                return Err(incomplete());
            }
            if picture && done > PICTURE as u64 {
                return Err(Error::Unsupported);
            }
            take(&buf[..n], done, size)?;
        }
        if size.is_some_and(|s| s != done) {
            return Err(incomplete());
        }
        Ok(if e.modified != 0 {
            e.modified
        } else {
            item.modified
        })
    }
    fn send(
        &self,
        parent: &Entry,
        name: &str,
        file: &mut File,
        c: &Cancel,
        report: Progress,
    ) -> Result<Item> {
        let meta = file.metadata().map_err(io)?;
        let size = meta.len();
        let modified = meta
            .modified()
            .ok()
            .and_then(|v| v.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        let (mut out, best) = self.turn(c, |w| w.writer(&parent.key, name, size, modified))?;
        let mut meter = Meter {
            report,
            last: None,
            size: Some(size),
        };
        let result = (|| {
            let mut data = vec![0; best.clamp(64 << 10, PICTURE)];
            let mut done = 0;
            loop {
                c.check()?;
                let n = file.read(&mut data).map_err(io)?;
                if n == 0 {
                    break;
                }
                if done + n as u64 > size {
                    return Err(incomplete());
                }
                let mut left = &data[..n];
                while !left.is_empty() {
                    let wrote = self.turn(c, |w| w.write(&mut out, left))?;
                    if wrote == 0 || wrote > left.len() {
                        return Err(incomplete());
                    }
                    done += wrote as u64;
                    left = &left[wrote..];
                    meter.step(done);
                }
            }
            if done != size {
                return Err(incomplete());
            }
            self.turn(c, |w| w.commit(&mut out))
        })();
        let key = match result {
            Ok(key) => key,
            Err(err) => {
                lock(&self.wire).abort(out);
                return Err(err);
            }
        };
        let item = Item {
            id: join(&parent.item.id, name),
            name: name.into(),
            size: Some(size),
            modified,
            ..Default::default()
        };
        self.remember(&Entry {
            key,
            kind: Kind::File,
            item: item.clone(),
        });
        Ok(item)
    }
}
impl<W: Wire> Provider for Cable<W> {
    fn caps(&self) -> Caps {
        self.current
            .try_lock()
            .ok()
            .and_then(|s| s.as_ref().map(|s| s.caps))
            .unwrap_or_else(base_caps)
    }
    fn list(&self, path: &str, c: &Cancel, sink: Sink) -> Result<()> {
        self.run(c, |s| {
            let mut started = false;
            let mut list = |e: &Entry| {
                if !e.item.is_dir {
                    return Err(missing());
                }
                if started {
                    return Err(missing());
                }
                s.children(&e.item.id, &e.key, c, |rows| {
                    started = true;
                    sink(rows.into_iter().map(|e| e.item).collect());
                    c.check()
                })
            };
            if path.is_empty() {
                let roots = s.roots(c)?;
                if roots.len() == 1 {
                    return list(&roots[0]);
                }
                sink(roots.into_iter().map(|e| e.item).collect());
                c.check()
            } else {
                s.lookup(path, c, list)
            }
        })
    }
    fn search(&self, query: &str, c: &Cancel, sink: Sink) -> Result<()> {
        self.run(c, |s| {
            let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
            let mut queue = VecDeque::from(s.roots(c)?);
            let mut seen = HashSet::new();
            while let Some(parent) = queue.pop_front() {
                c.check()?;
                if !seen.insert(parent.key.clone()) {
                    continue;
                }
                let result = s.children(&parent.item.id, &parent.key, c, |rows| {
                    let mut hits = Vec::new();
                    for e in rows {
                        let lower = e.item.name.to_lowercase();
                        if words.iter().all(|w| lower.contains(w)) {
                            hits.push(e.item.clone())
                        }
                        if e.item.is_dir {
                            queue.push_back(e)
                        }
                    }
                    if !hits.is_empty() {
                        sink(hits)
                    }
                    c.check()
                });
                if matches!(result, Err(Error::Offline(_) | Error::Cancelled)) {
                    result?
                }
            }
            Ok(())
        })
    }
    fn picture(&self, item: &Item, c: &Cancel) -> Result<Vec<u8>> {
        self.run(c, |s| {
            let mut bytes = Vec::new();
            s.receive(item, true, c, |b, _, _| {
                bytes.extend_from_slice(b);
                Ok(())
            })?;
            if bytes.is_empty() {
                return Err(Error::Unsupported);
            }
            Ok(bytes)
        })
    }
    fn download(&self, item: &Item, dest: &Path, c: &Cancel, report: Progress) -> Result<()> {
        c.check()?;
        if fs::symlink_metadata(dest).is_ok() {
            return Err(Error::Denied(
                "There is something with this name already.".into(),
            ));
        }
        let tmp = dest.with_file_name(format!(".{}.part", secrets::id()?));
        let mut file = File::create_new(&tmp).map_err(io)?;
        let result = (|| {
            let mut meter = Meter {
                report,
                last: None,
                size: item.size,
            };
            let modified = self.run(c, |s| {
                s.receive(item, false, c, |bytes, done, size| {
                    file.write_all(bytes).map_err(io)?;
                    meter.size = size;
                    meter.step(done);
                    Ok(())
                })
            })?;
            c.check()?;
            if let Some(t) = time(modified).filter(|_| modified != 0) {
                file.set_modified(t).map_err(io)?
            }
            file.sync_all().map_err(io)?;
            drop(file);
            c.check()?;
            // Another copy may have taken the name while the file was coming in.
            unsafe {
                MoveFileW(
                    &HSTRING::from(tmp.as_os_str()),
                    &HSTRING::from(dest.as_os_str()),
                )
            }
            .map_err(|_| Error::Other("Couldn't save the file here.".into()))
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
    fn upload(&self, path: &str, source: &Path, c: &Cancel, report: Progress) -> Result<Item> {
        c.check()?;
        let name = source
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(denied)?;
        valid(name)?;
        let _change = waiting(&self.changes, c)?;
        self.run(c, |s| {
            if !s.caps.upload {
                return Err(denied());
            }
            let mut src = File::open(source).map_err(io)?;
            let parent = s.lookup(path, c, |e| {
                s.available(e, name, None, c)?;
                Ok(e.clone())
            })?;
            s.send(&parent, name, &mut src, c, report)
        })
    }
    fn make_dir(&self, path: &str, name: &str, c: &Cancel) -> Result<Item> {
        c.check()?;
        valid(name)?;
        let _change = waiting(&self.changes, c)?;
        self.run(c, |s| {
            if !s.caps.make_dir {
                return Err(denied());
            }
            s.lookup(path, c, |e| {
                s.available(e, name, None, c)?;
                let key = s.turn(c, |w| w.folder(&e.key, name))?;
                let item = Item {
                    id: join(&e.item.id, name),
                    name: name.into(),
                    is_dir: true,
                    ..Default::default()
                };
                s.remember(&Entry {
                    key,
                    kind: Kind::Folder,
                    item: item.clone(),
                });
                Ok(item)
            })
        })
    }
    fn rename(&self, item: &Item, name: &str, c: &Cancel) -> Result<Item> {
        c.check()?;
        valid(name)?;
        let _change = waiting(&self.changes, c)?;
        self.run(c, |s| {
            if !s.caps.rename || item.id.is_empty() {
                return Err(denied());
            }
            s.lookup(&item.id, c, |e| {
                e.editable()?;
                let (path, _) = e.item.id.rsplit_once('/').ok_or_else(denied)?;
                let parent = s.resolve(path, c)?;
                s.available(&parent, name, Some(&e.key), c)?;
                s.turn(c, |w| w.rename(&e.key, name))?;
                lock(&s.paths).clear();
                Ok(Item {
                    id: join(path, name),
                    name: name.into(),
                    ..e.item.clone()
                })
            })
        })
    }
    fn delete(&self, item: &Item, c: &Cancel) -> Result<()> {
        c.check()?;
        let _change = waiting(&self.changes, c)?;
        self.run(c, |s| {
            if !s.caps.delete || item.id.is_empty() {
                return Err(denied());
            }
            s.lookup(&item.id, c, |e| {
                e.editable()?;
                s.turn(c, |w| w.delete(&e.key, e.item.is_dir))?;
                lock(&s.paths).clear();
                Ok(())
            })
        })
    }
}

mod wpd {
    use super::*;
    use windows::core::{Interface, PWSTR};
    use windows::Win32::Devices::PortableDevices::*;
    use windows::Win32::Foundation::{
        E_ACCESSDENIED, FILETIME, GENERIC_READ, GENERIC_WRITE, PROPERTYKEY, SYSTEMTIME,
    };
    use windows::Win32::System::{
        Com::{StructuredStorage::PROPVARIANT, *},
        Time::*,
        Variant::*,
    };

    pub(super) fn fail(e: windows::core::Error) -> Error {
        let code = e.code().0 as u32;
        match code {
            0x80070002 | 0x80070003 | 0x80070490 | 0x80030002 | 0x80030003 => missing(),
            0x80070005 | 0x80070013 | 0x80030005 | 0x80030013 => denied(),
            0x80004001 | 0x80070032 | 0x80030001 | 0x80004002 => Error::Unsupported,
            0x80070070 | 0x80070027 | 0x80030070 => {
                Error::Other("There isn't enough room on the device.".into())
            }
            0x80070006 | 0x80070014 | 0x8007006c | 0x800700d4 | 0x80070141 | 0x800701e3
            | 0x8007045d | 0x8007048c | 0x80070651 | 0x80070964 | 0x80070015 | 0x8007001f
            | 0x80070020 | 0x80070021 | 0x80070037 | 0x80070079 | 0x800700aa | 0x80070102
            | 0x800701b1 | 0x800703e3 | 0x8007048f | 0x800704cf | 0x800705b4 | 0x800710df
            | 0x80010108 | 0x800706ba | 0x800706be | 0x802a0006 => offline(),
            _ => Error::Other(format!("The device reported an error (0x{code:08X}).")),
        }
    }

    struct Mta(CO_MTA_USAGE_COOKIE);
    impl Drop for Mta {
        fn drop(&mut self) {
            unsafe {
                let _ = CoDecrementMTAUsage(self.0);
            }
        }
    }

    pub(super) struct Device {
        device: IPortableDevice,
        content: IPortableDeviceContent,
        properties: IPortableDeviceProperties,
        keys: IPortableDeviceKeyCollection,
        caps: Caps,
        // Dropped last so all the interfaces above still have an apartment when released.
        _mta: Mta,
    }
    // PortableDeviceFTM runs in the shared MTA. The session mutex serializes access, including to the key collection.
    unsafe impl Send for Device {}
    impl Drop for Device {
        fn drop(&mut self) {
            unsafe {
                let _ = self.device.Close();
            }
        }
    }

    fn values() -> windows::core::Result<IPortableDeviceValues> {
        unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
    }
    fn capabilities(device: &IPortableDevice) -> windows::core::Result<Caps> {
        unsafe {
            let commands = device.Capabilities()?.GetSupportedCommands()?;
            let mut caps = base_caps();
            let mut n = 0;
            commands.GetCount(&raw mut n)?;
            for i in 0..n {
                let mut key = PROPERTYKEY::default();
                commands.GetAt(i, &raw mut key)?;
                caps.upload |=
                    key == WPD_COMMAND_OBJECT_MANAGEMENT_CREATE_OBJECT_WITH_PROPERTIES_AND_DATA;
                caps.make_dir |=
                    key == WPD_COMMAND_OBJECT_MANAGEMENT_CREATE_OBJECT_WITH_PROPERTIES_ONLY;
                caps.delete |= key == WPD_COMMAND_OBJECT_MANAGEMENT_DELETE_OBJECTS;
                caps.rename |= key == WPD_COMMAND_OBJECT_PROPERTIES_SET;
            }
            Ok(caps)
        }
    }
    fn string(p: PWSTR) -> String {
        if p.is_null() {
            return String::new();
        }
        unsafe {
            let s = String::from_utf16_lossy(p.as_wide());
            CoTaskMemFree(Some(p.0.cast()));
            s
        }
    }
    pub(super) fn date(v: &PROPVARIANT) -> Option<i64> {
        unsafe {
            let value = &v.Anonymous.Anonymous;
            if value.vt != VT_DATE {
                return None;
            }
            let mut local = SYSTEMTIME::default();
            if VariantTimeToSystemTime(value.Anonymous.date, &mut local) == 0 {
                return None;
            }
            let mut utc = SYSTEMTIME::default();
            TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).ok()?;
            let mut ft = FILETIME::default();
            SystemTimeToFileTime(&utc, &mut ft).ok()?;
            let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
            Some((ticks / 10_000_000) as i64 - 11_644_473_600)
        }
    }
    pub(super) fn stamp(seconds: i64) -> Option<PROPVARIANT> {
        let ticks = u64::try_from(seconds.checked_add(11_644_473_600)?)
            .ok()?
            .checked_mul(10_000_000)?;
        let ft = FILETIME {
            dwHighDateTime: (ticks >> 32) as u32,
            dwLowDateTime: ticks as u32,
        };
        unsafe {
            let mut utc = SYSTEMTIME::default();
            FileTimeToSystemTime(&ft, &mut utc).ok()?;
            let mut local = SYSTEMTIME::default();
            SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
            let mut d = 0.0;
            if SystemTimeToVariantTime(&local, &mut d) == 0 {
                return None;
            }
            let mut v = PROPVARIANT::default();
            let value = &mut *v.Anonymous.Anonymous;
            value.vt = VT_DATE;
            value.Anonymous.date = d;
            Some(v)
        }
    }
    fn named(name: &str) -> windows::core::Result<IPortableDeviceValues> {
        let v = values()?;
        let s = HSTRING::from(name);
        unsafe {
            v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &s)?;
            v.SetStringValue(&WPD_OBJECT_NAME, &s)?;
        }
        Ok(v)
    }

    impl Device {
        pub(super) fn open(id: &str, readonly: bool) -> Result<Self> {
            unsafe {
                let mta = Mta(CoIncrementMTAUsage().map_err(fail)?);
                let client = values().map_err(fail)?;
                client
                    .SetStringValue(&WPD_CLIENT_NAME, &HSTRING::from("FileManager"))
                    .map_err(fail)?;
                for (key, n) in [
                    (WPD_CLIENT_MAJOR_VERSION, 1),
                    (WPD_CLIENT_MINOR_VERSION, 0),
                    (WPD_CLIENT_REVISION, 0),
                    (WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE, 0x20000),
                ] {
                    client.SetUnsignedIntegerValue(&key, n).map_err(fail)?;
                }
                let id = HSTRING::from(id);
                let device: IPortableDevice =
                    CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER)
                        .map_err(fail)?;
                let start = |write: bool| -> windows::core::Result<()> {
                    let access = GENERIC_READ.0 | if write { GENERIC_WRITE.0 } else { 0 };
                    client.SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, access)?;
                    device.Open(&id, &client)
                };
                let write = match start(!readonly) {
                    Ok(()) => !readonly,
                    Err(e) if !readonly && e.code() == E_ACCESSDENIED => {
                        start(false).map_err(fail)?;
                        false
                    }
                    Err(e) => return Err(fail(e)),
                };
                let content = device.Content().map_err(fail)?;
                let properties = content.Properties().map_err(fail)?;
                let keys: IPortableDeviceKeyCollection =
                    CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)
                        .map_err(fail)?;
                for key in [
                    WPD_OBJECT_ORIGINAL_FILE_NAME,
                    WPD_OBJECT_NAME,
                    WPD_OBJECT_CONTENT_TYPE,
                    WPD_FUNCTIONAL_OBJECT_CATEGORY,
                    WPD_OBJECT_SIZE,
                    WPD_OBJECT_DATE_MODIFIED,
                    WPD_OBJECT_DATE_CREATED,
                    WPD_OBJECT_ISHIDDEN,
                    WPD_OBJECT_ISSYSTEM,
                ] {
                    keys.Add(&key).map_err(fail)?;
                }
                let caps = if write {
                    capabilities(&device).unwrap_or_else(|_| base_caps())
                } else {
                    base_caps()
                };
                Ok(Self {
                    device,
                    content,
                    properties,
                    keys,
                    caps,
                    _mta: mta,
                })
            }
        }

        fn object(&self, key: String) -> Result<Object> {
            unsafe {
                let v = self
                    .properties
                    .GetValues(&HSTRING::from(&key), &self.keys)
                    .map_err(fail)?;
                let name = |k: &PROPERTYKEY| {
                    v.GetStringValue(k)
                        .ok()
                        .map(string)
                        .filter(|s| !s.is_empty())
                };
                let name = name(&WPD_OBJECT_ORIGINAL_FILE_NAME)
                    .or_else(|| name(&WPD_OBJECT_NAME))
                    .unwrap_or_else(|| "_".into());
                let ty = v.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE).map_err(fail)?;
                let kind = if ty == WPD_CONTENT_TYPE_FOLDER {
                    Kind::Folder
                } else if ty == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT {
                    if v.GetGuidValue(&WPD_FUNCTIONAL_OBJECT_CATEGORY).ok()
                        == Some(WPD_FUNCTIONAL_CATEGORY_STORAGE)
                    {
                        Kind::Storage
                    } else {
                        Kind::Function
                    }
                } else {
                    Kind::File
                };
                let flag = |k: &PROPERTYKEY| v.GetBoolValue(k).is_ok_and(|b| b.as_bool());
                let hidden = flag(&WPD_OBJECT_ISHIDDEN) || flag(&WPD_OBJECT_ISSYSTEM);
                let size = v.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE).ok();
                let modified = [WPD_OBJECT_DATE_MODIFIED, WPD_OBJECT_DATE_CREATED]
                    .iter()
                    .find_map(|k| date(&v.GetValue(k).ok()?))
                    .unwrap_or(0);
                Ok(Object {
                    key,
                    name,
                    kind,
                    hidden,
                    size,
                    modified,
                })
            }
        }
    }
    impl Wire for Device {
        type Cursor = (IEnumPortableDeviceObjectIDs, VecDeque<String>);
        type Input = IStream;
        type Output = IPortableDeviceDataStream;
        fn caps(&self) -> Caps {
            self.caps
        }
        fn next(
            &mut self,
            parent: &str,
            cursor: &mut Option<Self::Cursor>,
            c: &Cancel,
        ) -> Result<Vec<Object>> {
            unsafe {
                let first = cursor.is_none();
                if first {
                    let id = HSTRING::from(parent);
                    let p = if parent.is_empty() {
                        WPD_DEVICE_OBJECT_ID
                    } else {
                        PCWSTR(id.as_ptr())
                    };
                    *cursor = Some((
                        self.content.EnumObjects(0, p, None).map_err(fail)?,
                        VecDeque::new(),
                    ));
                }
                let (objects, ids) = cursor.as_mut().ok_or_else(offline)?;
                loop {
                    if ids.is_empty() {
                        let mut pointers = [PWSTR::null(); 64];
                        let mut fetched = 0;
                        let status = objects.Next(&mut pointers, &mut fetched);
                        // Free the entire batch even on cancellation or a driver error.
                        let batch = pointers.map(string);
                        status.ok().map_err(fail)?;
                        if fetched == 0 {
                            return Ok(Vec::new());
                        }
                        ids.extend(
                            batch
                                .into_iter()
                                .take(fetched as usize)
                                .filter(|k| !k.is_empty()),
                        );
                        if ids.is_empty() {
                            return Err(incomplete());
                        }
                    }
                    // Show the first few pictures while the rest of their details are still coming in.
                    let n = if first && !parent.is_empty() {
                        ids.len().min(8)
                    } else {
                        ids.len()
                    };
                    let mut rows = Vec::new();
                    for key in ids.drain(..n) {
                        c.check()?;
                        match self.object(key) {
                            Ok(obj) => rows.push(obj),
                            Err(Error::NotFound(_)) => continue,
                            Err(e) => return Err(e),
                        }
                    }
                    if !rows.is_empty() {
                        return Ok(rows);
                    }
                    c.check()?;
                }
            }
        }
        fn reader(&mut self, key: &str, picture: bool) -> Result<(IStream, usize)> {
            let resource = if picture {
                WPD_RESOURCE_THUMBNAIL
            } else {
                WPD_RESOURCE_DEFAULT
            };
            let (mut best, mut stream) = (0, None);
            unsafe {
                self.content
                    .Transfer()
                    .map_err(fail)?
                    .GetStream(
                        &HSTRING::from(key),
                        &resource,
                        STGM_READ.0,
                        &mut best,
                        &mut stream,
                    )
                    .map_err(fail)?
            }
            Ok((stream.ok_or(Error::Unsupported)?, best as usize))
        }
        fn read(&mut self, input: &mut IStream, buf: &mut [u8]) -> Result<usize> {
            let mut n = 0;
            unsafe {
                input
                    .Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut n))
                    .ok()
                    .map_err(fail)?
            }
            Ok(n as usize)
        }
        fn writer(
            &mut self,
            parent: &str,
            name: &str,
            size: u64,
            modified: i64,
        ) -> Result<(Self::Output, usize)> {
            unsafe {
                let v = named(name).map_err(fail)?;
                v.SetStringValue(&WPD_OBJECT_PARENT_ID, &HSTRING::from(parent))
                    .map_err(fail)?;
                v.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size)
                    .map_err(fail)?;
                v.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_GENERIC_FILE)
                    .map_err(fail)?;
                v.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_UNSPECIFIED)
                    .map_err(fail)?;
                if let Some(d) = stamp(modified).filter(|_| modified != 0) {
                    v.SetValue(&WPD_OBJECT_DATE_MODIFIED, &d).map_err(fail)?
                }
                let (mut stream, mut best) = (None, 0);
                self.content
                    .CreateObjectWithPropertiesAndData(
                        &v,
                        &mut stream,
                        &mut best,
                        std::ptr::null_mut(),
                    )
                    .map_err(fail)?;
                let stream = stream.ok_or(Error::Unsupported)?;
                let out = stream.cast().map_err(|e| {
                    let _ = stream.Revert();
                    fail(e)
                })?;
                Ok((out, best as usize))
            }
        }
        fn write(&mut self, out: &mut Self::Output, data: &[u8]) -> Result<usize> {
            let mut n = 0;
            unsafe {
                out.Write(data.as_ptr().cast(), data.len() as u32, Some(&mut n))
                    .ok()
                    .map_err(fail)?
            }
            Ok(n as usize)
        }
        fn commit(&mut self, out: &mut Self::Output) -> Result<String> {
            unsafe {
                out.Commit(STGC_DEFAULT).map_err(fail)?;
                let key = string(out.GetObjectID().map_err(fail)?);
                if key.is_empty() {
                    return Err(incomplete());
                }
                Ok(key)
            }
        }
        fn abort(&mut self, out: Self::Output) {
            // Never guess by name. A different file could have appeared in the meantime.
            unsafe {
                let id = out.GetObjectID().ok().map(string);
                let _ = out.Cancel();
                let id = id.or_else(|| out.GetObjectID().ok().map(string));
                drop(out);
                if let Some(key) = id.filter(|k| !k.is_empty()) {
                    let _ = self.delete(&key, false);
                }
            }
        }
        fn folder(&mut self, parent: &str, name: &str) -> Result<String> {
            unsafe {
                let v = named(name).map_err(fail)?;
                v.SetStringValue(&WPD_OBJECT_PARENT_ID, &HSTRING::from(parent))
                    .map_err(fail)?;
                v.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER)
                    .map_err(fail)?;
                let mut key = PWSTR::null();
                let result = self.content.CreateObjectWithPropertiesOnly(&v, &mut key);
                let id = string(key);
                result.map_err(fail)?;
                if id.is_empty() {
                    return Err(incomplete());
                }
                Ok(id)
            }
        }
        fn rename(&mut self, key: &str, name: &str) -> Result<()> {
            unsafe {
                let v = named(name).map_err(fail)?;
                let result = self
                    .properties
                    .SetValues(&HSTRING::from(key), &v)
                    .map_err(fail)?;
                for k in [WPD_OBJECT_ORIGINAL_FILE_NAME, WPD_OBJECT_NAME] {
                    if let Ok(hr) = result.GetErrorValue(&k) {
                        hr.ok().map_err(fail)?
                    }
                }
                Ok(())
            }
        }
        fn delete(&mut self, key: &str, folder: bool) -> Result<()> {
            unsafe {
                let ids: IPortableDevicePropVariantCollection = CoCreateInstance(
                    &PortableDevicePropVariantCollection,
                    None,
                    CLSCTX_INPROC_SERVER,
                )
                .map_err(fail)?;
                // WPD needs a wide string here. A BSTR looks the same but is refused.
                let wide: Vec<_> = key.encode_utf16().chain([0]).collect();
                let p = CoTaskMemAlloc(std::mem::size_of_val(wide.as_slice())).cast::<u16>();
                if p.is_null() {
                    return Err(Error::Other("There isn't enough memory.".into()));
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                let mut v = PROPVARIANT::default();
                let value = &mut *v.Anonymous.Anonymous;
                value.vt = VT_LPWSTR;
                value.Anonymous.pwszVal = PWSTR(p);
                ids.Add(&v).map_err(fail)?;
                let flags = if folder {
                    PORTABLE_DEVICE_DELETE_WITH_RECURSION
                } else {
                    PORTABLE_DEVICE_DELETE_NO_RECURSION
                };
                let mut results = None;
                self.content
                    .Delete(flags.0 as u32, &ids, &mut results)
                    .map_err(fail)?;
                // It says that it worked. What the device didn't allow is only in here.
                let mut said = PROPVARIANT::default();
                if results.is_some_and(|r| r.GetAt(0, &mut said).is_ok()) {
                    let v = &*said.Anonymous.Anonymous;
                    if v.vt == VT_ERROR {
                        windows::core::HRESULT(v.Anonymous.scode).ok().map_err(fail)?;
                    }
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    const WHEN: i64 = 1_700_000_000;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(secrets::id().unwrap());
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
        fn count(&self) -> usize {
            fs::read_dir(&self.0).unwrap().count()
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct Disk {
        children: HashMap<String, Vec<Object>>,
        contents: HashMap<String, Vec<u8>>,
        visits: usize,
        refused: String,
        lost_page: bool,
        lost_read: bool,
        fail_write: bool,
        readonly: bool,
        next: usize,
        pending: usize,
    }
    impl Disk {
        fn add(&mut self, parent: &str, name: &str, kind: Kind, data: &[u8]) -> String {
            self.next += 1;
            let key = self.next.to_string();
            self.children
                .entry(parent.into())
                .or_default()
                .push(Object {
                    name: name.into(),
                    key: key.clone(),
                    kind,
                    hidden: false,
                    size: (kind == Kind::File).then_some(data.len() as u64),
                    modified: WHEN,
                });
            if kind == Kind::File {
                self.contents.insert(key.clone(), data.to_vec());
            } else {
                self.children.insert(key.clone(), Vec::new());
            }
            key
        }
        fn sample(start: usize) -> Self {
            let mut d = Disk {
                next: start,
                ..Default::default()
            };
            let root = d.add("", "Storage", Kind::Storage, &[]);
            let folder = d.add(&root, "DCIM", Kind::Folder, &[]);
            d.add(&folder, "Day Photo.jpg", Kind::File, &vec![7; 150_000]);
            d.add(&root, "Empty", Kind::File, &[]);
            d
        }
        fn remove(&mut self, key: &str) {
            if let Some(children) = self.children.remove(key) {
                for e in children {
                    self.remove(&e.key)
                }
            }
            self.contents.remove(key);
            for v in self.children.values_mut() {
                v.retain(|e| e.key != key)
            }
        }
    }
    struct Toy(Arc<Mutex<Disk>>);
    struct Pending {
        parent: String,
        name: String,
        data: Vec<u8>,
        size: u64,
        modified: i64,
    }
    impl Wire for Toy {
        type Cursor = usize;
        type Input = Cursor<Vec<u8>>;
        type Output = Pending;
        fn caps(&self) -> Caps {
            let may = !lock(&self.0).readonly;
            Caps {
                upload: may,
                make_dir: may,
                delete: may,
                rename: may,
                ..base_caps()
            }
        }
        fn next(
            &mut self,
            parent: &str,
            at: &mut Option<usize>,
            _: &Cancel,
        ) -> Result<Vec<Object>> {
            let mut d = lock(&self.0);
            if !parent.is_empty() && d.refused == parent {
                return Err(denied());
            }
            let i = at.get_or_insert(0);
            if *i > 0 && d.lost_page {
                return Err(offline());
            }
            let v = d.children.get(parent);
            if !parent.is_empty() && v.is_none() {
                return Err(missing());
            }
            let rows: Vec<_> = v.into_iter().flatten().skip(*i).take(64).cloned().collect();
            *i += rows.len();
            d.visits += rows.len();
            Ok(rows)
        }
        fn reader(&mut self, key: &str, picture: bool) -> Result<(Self::Input, usize)> {
            let d = lock(&self.0);
            let data = d.contents.get(key).ok_or_else(missing)?;
            Ok((
                Cursor::new(if picture && data.len() < PICTURE {
                    vec![42]
                } else {
                    data.clone()
                }),
                65536,
            ))
        }
        fn read(&mut self, input: &mut Self::Input, b: &mut [u8]) -> Result<usize> {
            if input.position() > 0 && lock(&self.0).lost_read {
                return Err(offline());
            }
            input.read(b).map_err(io)
        }
        fn writer(
            &mut self,
            parent: &str,
            name: &str,
            size: u64,
            modified: i64,
        ) -> Result<(Pending, usize)> {
            lock(&self.0).pending += 1;
            Ok((
                Pending {
                    parent: parent.into(),
                    name: name.into(),
                    size,
                    modified,
                    data: vec![],
                },
                65536,
            ))
        }
        fn write(&mut self, out: &mut Pending, b: &[u8]) -> Result<usize> {
            if !out.data.is_empty() && lock(&self.0).fail_write {
                return Err(incomplete());
            }
            let n = b.len().min(4096);
            out.data.extend_from_slice(&b[..n]);
            Ok(n)
        }
        fn commit(&mut self, out: &mut Pending) -> Result<String> {
            let mut d = lock(&self.0);
            assert_eq!(out.size, out.data.len() as u64);
            assert!(out.modified > 0);
            d.pending -= 1;
            Ok(d.add(&out.parent, &out.name, Kind::File, &out.data))
        }
        fn abort(&mut self, _: Pending) {
            lock(&self.0).pending -= 1
        }
        fn folder(&mut self, parent: &str, name: &str) -> Result<String> {
            Ok(lock(&self.0).add(parent, name, Kind::Folder, &[]))
        }
        fn rename(&mut self, key: &str, name: &str) -> Result<()> {
            let mut d = lock(&self.0);
            let obj = d
                .children
                .values_mut()
                .flatten()
                .find(|e| e.key == key)
                .ok_or_else(missing)?;
            obj.name = name.into();
            Ok(())
        }
        fn delete(&mut self, key: &str, folder: bool) -> Result<()> {
            let mut d = lock(&self.0);
            if !(if folder {
                d.children.contains_key(key)
            } else {
                d.contents.contains_key(key)
            }) {
                return Err(missing());
            }
            d.remove(key);
            Ok(())
        }
    }
    fn toy(d: Disk) -> (Arc<Cable<Toy>>, Arc<Mutex<Disk>>) {
        let disk = Arc::new(Mutex::new(d));
        let copy = disk.clone();
        (Arc::new(Cable::new(move || Ok(Toy(copy.clone())))), disk)
    }
    fn rows(p: &Cable<Toy>, path: &str) -> Vec<Item> {
        let mut all = vec![];
        p.list(path, &Cancel::new(), &mut |r| all.extend(r))
            .unwrap();
        all
    }
    fn photo(p: &Cable<Toy>) -> Item {
        rows(p, "Storage/DCIM").remove(0)
    }
    fn quiet(_: u64, _: Option<u64>) {}

    #[test]
    fn roots_and_names() {
        let (p, d) = toy(Disk::default());
        assert_eq!(p.caps(), base_caps());
        assert!(matches!(
            p.list("", &Cancel::new(), &mut |_| {}),
            Err(Error::Offline(_))
        ));
        *lock(&d) = Disk::sample(0);
        let items = rows(&p, "");
        assert_eq!(items[0].id, "Storage/DCIM");
        assert!(p.caps().delete);
        {
            let mut d = lock(&d);
            d.add("", "SD card", Kind::Storage, &[]);
            d.add("", "Other", Kind::Function, &[]);
            for name in [
                "a/b.jpg",
                "a/b.jpg",
                "AB.jpg",
                "CON",
                "a?b.jpg",
                "ab (2).jpg",
                "hidden",
            ] {
                d.add("2", name, Kind::File, &[]);
            }
            d.children.get_mut("2").unwrap().last_mut().unwrap().hidden = true;
        }
        let roots = rows(&p, "");
        assert_eq!(
            roots.iter().map(|e| &*e.name).collect::<Vec<_>>(),
            ["Storage", "SD card"]
        );
        let a = rows(&p, "storage/dcim");
        assert_eq!(a.len(), 7);
        assert!(matches!(
            p.make_dir("Storage/DCIM", "HIDDEN", &Cancel::new()),
            Err(Error::Denied(_))
        ));
        assert_eq!(a[2].id, "Storage/DCIM/a\u{2}b.jpg\u{1}2");
        assert_eq!(a[2].name, "ab (2).jpg");
        assert_eq!(a[4].name, "_CON");
        let mut used = HashSet::new();
        for e in a {
            assert!(used.insert(e.name.to_lowercase()));
            assert_eq!(e.name, safe_file_name(&e.name))
        }
    }

    #[test]
    fn stale_and_reconnected() {
        let opens = Arc::new(AtomicUsize::new(0));
        let d = Arc::new(Mutex::new(Disk::sample(0)));
        let p = Cable::new({
            let d = d.clone();
            let n = opens.clone();
            move || {
                n.fetch_add(1, Ordering::Relaxed);
                Ok(Toy(d.clone()))
            }
        });
        assert!(!p.caps().upload);
        let item = photo(&p);
        let c = Cancel::new();
        *lock(&d) = Disk::sample(20);
        assert_eq!(p.picture(&item, &c).unwrap(), [42]);
        assert_eq!(opens.load(Ordering::Relaxed), 1);
        lock(&d).lost_page = true;
        let mut got = 0;
        assert!(matches!(
            p.list("Storage/DCIM", &c, &mut |r| got += r.len()),
            Err(Error::Offline(_))
        ));
        assert_eq!(got, 1);
        assert!(!p.caps().delete);
        *lock(&d) = Disk::sample(50);
        assert_eq!(p.picture(&item, &c).unwrap(), [42]);
        assert_eq!(opens.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn downloads() {
        let (p, d) = toy(Disk::sample(0));
        let item = photo(&p);
        let dir = Temp::new();
        let dest = dir.path("copy");
        let c = Cancel::new();
        lock(&d).lost_read = true;
        assert!(matches!(
            p.download(&item, &dest, &c, &mut quiet),
            Err(Error::Offline(_))
        ));
        lock(&d).lost_read = false;
        assert_eq!(dir.count(), 0);
        let stop = Cancel::new();
        assert_eq!(
            p.download(&item, &dest, &stop, &mut |_, _| stop.cancel()),
            Err(Error::Cancelled)
        );
        assert_eq!(dir.count(), 0);
        lock(&d).contents.get_mut("3").unwrap().truncate(123);
        assert!(p.download(&item, &dest, &c, &mut quiet).is_err());
        assert_eq!(dir.count(), 0);
        lock(&d).contents.insert("3".into(), vec![7; 150_000]);
        assert!(p
            .download(&item, &dest, &c, &mut |_, _| fs::write(&dest, "old")
                .unwrap())
            .is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        assert!(p.download(&item, &dest, &c, &mut quiet).is_err());
        assert_eq!(dir.count(), 1);
        fs::remove_file(&dest).unwrap();
        p.download(&item, &dest, &c, &mut quiet).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), vec![7; 150_000]);
        assert_eq!(
            fs::metadata(&dest).unwrap().modified().unwrap(),
            time(WHEN).unwrap()
        );
        let empty = rows(&p, "").remove(1);
        p.download(&empty, &dir.path("zero"), &c, &mut quiet)
            .unwrap();
        assert_eq!(fs::metadata(dir.path("zero")).unwrap().len(), 0);
        lock(&d).contents.insert("3".into(), vec![0; PICTURE + 1]);
        assert_eq!(p.picture(&item, &c), Err(Error::Unsupported));
    }

    #[test]
    fn changes() {
        let (p, d) = toy(Disk::sample(0));
        let dir = Temp::new();
        let src = dir.path("empty");
        fs::write(&src, vec![1; 130_000]).unwrap();
        let c = Cancel::new();
        let taken =
            Error::Denied("There is something with this name on the device already.".into());
        assert_eq!(p.upload("", &src, &c, &mut quiet), Err(taken.clone()));
        assert_eq!(p.make_dir("", "dcim", &c), Err(taken.clone()));
        for name in ["..", "hi/there", "x:y", "NUL", "a."] {
            assert!(p.make_dir("", name, &c).is_err())
        }
        let folder = p.make_dir("", "New", &c).unwrap();
        assert_eq!(p.rename(&folder, "EMPTY", &c), Err(taken));
        let folder = p.rename(&folder, "Album", &c).unwrap();
        let stop = Cancel::new();
        assert_eq!(
            p.upload(&folder.id, &src, &stop, &mut |_, _| stop.cancel()),
            Err(Error::Cancelled)
        );
        assert_eq!(lock(&d).pending, 0);
        lock(&d).fail_write = true;
        assert!(p.upload(&folder.id, &src, &c, &mut quiet).is_err());
        assert_eq!(lock(&d).pending, 0);
        assert!(rows(&p, &folder.id).is_empty());
        lock(&d).fail_write = false;
        let f = p.upload(&folder.id, &src, &c, &mut quiet).unwrap();
        assert_eq!(f.id, "Storage/Album/empty");
        assert_eq!(rows(&p, &folder.id)[0].size, Some(130_000));
        p.delete(&folder, &c).unwrap();
        assert_eq!(lock(&d).contents.len(), 2);
        let storage = Item {
            id: "Storage".into(),
            ..Default::default()
        };
        assert!(matches!(p.delete(&storage, &c), Err(Error::Denied(_))));
        assert!(matches!(
            p.rename(&storage, "New", &c),
            Err(Error::Denied(_))
        ));
        lock(&d).add("1", "System", Kind::Function, &[]);
        assert!(matches!(
            p.delete(&rows(&p, "")[2], &c),
            Err(Error::Denied(_))
        ));
        let mut read = Disk::sample(0);
        read.readonly = true;
        let (p, _) = toy(read);
        assert_eq!(p.make_dir("", "New", &c), Err(denied()));
        assert_eq!(p.caps(), base_caps());
    }

    #[test]
    fn search_and_cancel() {
        let mut d = Disk::sample(0);
        let bad = d.add("1", "Unavailable", Kind::Folder, &[]);
        d.refused = bad;
        d.add("1", "Photo Day.png", Kind::File, &[]);
        let (p, _) = toy(d);
        let mut hits = vec![];
        p.search("day pHoTo", &Cancel::new(), &mut |r| hits.extend(r))
            .unwrap();
        assert_eq!(
            hits.iter().map(|e| &*e.name).collect::<Vec<_>>(),
            ["Photo Day.png", "Day Photo.jpg"]
        );
        let stop = Cancel::new();
        assert_eq!(
            p.search("photo", &stop, &mut |_| stop.cancel()),
            Err(Error::Cancelled)
        );
        let c = Cancel::new();
        let d = Temp::new();
        let dest = d.path("copy");
        let item = &hits[0];
        assert_eq!(p.list("", &c, &mut |_| c.cancel()), Err(Error::Cancelled));
        assert_eq!(
            p.download(item, &dest, &c, &mut quiet),
            Err(Error::Cancelled)
        );
        assert_eq!(p.picture(item, &c), Err(Error::Cancelled));
        assert_eq!(p.upload("", &dest, &c, &mut quiet), Err(Error::Cancelled));
        assert_eq!(p.make_dir("", "New", &c), Err(Error::Cancelled));
        assert_eq!(p.rename(item, "New", &c), Err(Error::Cancelled));
        assert_eq!(p.delete(item, &c), Err(Error::Cancelled));
        assert_eq!(d.count(), 0);
    }

    #[test]
    fn large_folder() {
        let mut disk = Disk::default();
        let root = disk.add("", "Storage", Kind::Storage, &[]);
        for i in 0..10_000 {
            disk.add(&root, &format!("photo {i}.jpg"), Kind::File, &[]);
        }
        let (p, d) = toy(disk);
        let mut count = 0;
        let start = Instant::now();
        let mut first = None;
        p.list("", &Cancel::new(), &mut |r| {
            first.get_or_insert(start.elapsed());
            assert!(r.len() <= 64);
            count += r.len();
        })
        .unwrap();
        println!("{} {:?} {:?}", count, first.unwrap(), start.elapsed());
        assert_eq!(count, 10_000);
        assert_eq!(lock(&d).visits, 10_001);
        let session = lock(&p.current).clone().unwrap();
        let mut e = session.resolve("Storage", &Cancel::new()).unwrap();
        for i in 0..LIMIT {
            e.item.id = format!("Storage/{i}");
            session.remember(&e);
        }
        assert!(lock(&session.paths).len() < LIMIT);
        assert_eq!(
            session
                .resolve("Storage/photo 1.jpg", &Cancel::new())
                .unwrap()
                .item
                .name,
            "photo 1.jpg"
        );
    }

    #[test]
    fn transfers_take_turns() {
        let (p, _) = toy(Disk::sample(0));
        let item = photo(&p);
        let d = Temp::new();
        let (start, wait) = std::sync::mpsc::channel();
        let (send, recv) = std::sync::mpsc::channel();
        let other = p.clone();
        let worker = std::thread::spawn(move || {
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
            send.send(rows(&other, "").len()).unwrap();
        });
        let mut first = true;
        p.download(&item, &d.path("test"), &Cancel::new(), &mut |_, _| {
            if first {
                first = false;
                start.send(()).unwrap();
                assert_eq!(recv.recv_timeout(Duration::from_secs(3)).unwrap(), 2);
            }
        })
        .unwrap();
        worker.join().unwrap();
        let mut threads = vec![];
        for _ in 0..4 {
            let p = p.clone();
            threads.push(std::thread::spawn(move || {
                p.make_dir("", "Same", &Cancel::new())
            }));
        }
        assert_eq!(
            threads
                .into_iter()
                .map(|t| t.join().unwrap())
                .filter(Result::is_ok)
                .count(),
            1
        );
    }

    #[test]
    fn dates_and_errors() {
        let v = wpd::stamp(WHEN).unwrap();
        assert_eq!(wpd::date(&v), Some(WHEN));
        let err = |code: u32| {
            wpd::fail(windows::core::Error::from_hresult(windows::core::HRESULT(
                code as i32,
            )))
        };
        assert_eq!(err(0x8007048f), offline());
        assert_eq!(err(0x800700d4), offline());
        assert_eq!(err(0x80070005), denied());
        assert_eq!(err(0x80070002), missing());
        assert_eq!(err(0x80070032), Error::Unsupported);
        assert!(matches!(err(0x80070070), Error::Other(_)));
    }

    #[test]
    fn cancelled_while_another_job_waits() {
        let (p, _) = toy(Disk::sample(0));
        let _change = lock(&p.changes);
        let c = Cancel::new();
        let stop = c.clone();
        let other = p.clone();
        let worker = std::thread::spawn(move || other.make_dir("", "New", &stop));
        std::thread::sleep(Duration::from_millis(30));
        c.cancel();
        assert_eq!(worker.join().unwrap(), Err(Error::Cancelled));
    }

    #[test]
    #[ignore]
    fn attached_read_only() {
        fn measure() -> Result<(usize, usize, Duration, Duration)> {
            let id = interfaces().into_iter().next().ok_or_else(offline)?;
            let start = Instant::now();
            let mut w = wpd::Device::open(&id, true)?;
            let opened = start.elapsed();
            let c = Cancel::new();
            let mut count = 0;
            let mut queue = VecDeque::from([(String::new(), 0)]);
            while let Some((parent, level)) = queue.pop_front() {
                let mut cursor = None;
                loop {
                    let batch = w.next(&parent, &mut cursor, &c)?;
                    if batch.is_empty() {
                        break;
                    }
                    for obj in batch.into_iter().filter(|o| !o.hidden) {
                        count += 1;
                        if obj.kind == Kind::File {
                            let (mut input, _) = w.reader(&obj.key, false)?;
                            let mut buf = vec![0; 65536];
                            let mut n = 0;
                            while n < buf.len() {
                                let got = w.read(&mut input, &mut buf[n..])?;
                                if got == 0 {
                                    break;
                                }
                                n += got;
                            }
                            return Ok((count, n, opened, start.elapsed()));
                        }
                        if level == 0 {
                            queue.push_back((obj.key, 1))
                        }
                    }
                }
            }
            Ok((count, 0, opened, start.elapsed()))
        }
        match measure() {
            Ok((count, n, opened, elapsed)) => println!("{count} {n} {opened:?} {elapsed:?}"),
            Err(_) => panic!("0"),
        }
    }
}
