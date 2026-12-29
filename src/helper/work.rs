//! The helper that works on files: copying, archives, conversions, checksums and searches.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use fileops::{Answer, Clash, Error, Progress, Retry, Watcher};
use windows::Win32::Security::Cryptography::*;
use windows::Win32::System::Threading::*;

use super::{read, Ask, Failure, Out, Outcome, Tell, Why};
use crate::sys::turn::Turn;
use crate::sys::{list, wide};

/// One running job, and what the window has said about it.
struct Live {
    id: u32,
    out: Arc<Out>,
    stop: AtomicBool,
    said: Mutex<Said>,
    heard: Condvar,
    /// When progress was last reported, so a fast job doesn't flood the pipe.
    last: Mutex<Option<Instant>>,
}

#[derive(Default)]
struct Said {
    paused: bool,
    answer: Option<Answer>,
    /// The answer to every clash of files, and to every one with a folder.
    answer_all: [Option<Answer>; 2],
    /// Whether the open question is one with a folder.
    folder: bool,
    retry: Option<Retry>,
    skip_all: bool,
}

impl Live {
    /// Waits for the window to say something. `None` when the job was stopped meanwhile.
    fn wait<T>(&self, mut take: impl FnMut(&mut Said) -> Option<T>) -> Option<T> {
        let mut s = self.said.lock().unwrap();
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(v) = take(&mut s) {
                return Some(v);
            }
            s = self.heard.wait_timeout(s, Duration::from_millis(500)).unwrap().0;
        }
    }
    fn say(&self, t: Tell) {
        self.out.say(self.id, &t);
    }
    fn report(&self, p: Progress, now: &str) {
        let mut last = self.last.lock().unwrap();
        if last.is_some_and(|l| l.elapsed() < Duration::from_millis(60)) {
            return;
        }
        *last = Some(Instant::now());
        drop(last);
        self.say(Tell::Progress { p, now: now.into() });
    }
}

impl Watcher for Live {
    fn progress(&self, p: Progress, current: &Path) {
        self.say(Tell::Progress { p, now: current.file_name().unwrap_or(current.as_os_str()).to_string_lossy().into_owned() });
    }
    fn clash(&self, c: &Clash) -> Answer {
        // Folders can't be replaced, so an answer for all files isn't one for them.
        let folder = c.source_dir || c.dest_dir;
        {
            let mut s = self.said.lock().unwrap();
            if let Some(a) = s.answer_all[usize::from(folder)] {
                return a;
            }
            s.folder = folder;
        }
        self.say(Tell::Clash(c.clone()));
        self.wait(|s| s.answer.take()).unwrap_or(Answer::Stop)
    }
    fn trouble(&self, path: &Path, e: &Error) -> Retry {
        if self.said.lock().unwrap().skip_all {
            return Retry::Skip;
        }
        let why = match e {
            Error::Denied => Why::Denied,
            Error::InUse => Why::InUse,
            Error::DiskFull => Why::Full,
            _ => Why::Other,
        };
        self.say(Tell::Trouble { path: path.into(), text: e.to_string(), why });
        self.wait(|s| s.retry.take()).unwrap_or(Retry::Stop)
    }
    fn go_on(&self) -> bool {
        if self.said.lock().unwrap().paused {
            self.wait(|s| (!s.paused).then_some(()));
        }
        !self.stop.load(Ordering::Relaxed)
    }
}

pub fn run(quiet: bool) {
    if quiet {
        // Lowers reading from the disk along with everything else.
        unsafe {
            let _ = SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN);
        }
    }
    serve(io::stdin().lock(), Arc::new(Out::new()));
    super::leave()
}

/// Does what it is asked for until nobody asks any more.
pub fn serve(mut input: impl Read, out: Arc<Out>) {
    let jobs: Arc<Mutex<HashMap<u32, Arc<Live>>>> = Arc::default();
    while let Ok((id, ask, _)) = read::<Ask>(&mut input) {
        let running = jobs.lock().unwrap().get(&id).cloned();
        if let Some(l) = running {
            let mut s = l.said.lock().unwrap();
            match ask {
                Ask::Answer { answer, all } => {
                    s.answer = Some(answer);
                    if all {
                        let folder = usize::from(s.folder);
                        s.answer_all[folder] = Some(answer);
                    }
                }
                Ask::Retry { retry, all } => {
                    s.retry = Some(retry);
                    s.skip_all |= all && retry == Retry::Skip;
                }
                Ask::Pause(on) => s.paused = on,
                Ask::Stop => l.stop.store(true, Ordering::Relaxed),
                _ => {}
            }
            drop(s);
            l.heard.notify_all();
            continue;
        }
        if matches!(ask, Ask::Answer { .. } | Ask::Retry { .. } | Ask::Pause(_) | Ask::Stop) {
            continue;
        }
        let live = Arc::new(Live { id, out: out.clone(), stop: AtomicBool::new(false), said: Mutex::default(), heard: Condvar::new(), last: Mutex::new(None) });
        jobs.lock().unwrap().insert(id, live.clone());
        let all = jobs.clone();
        std::thread::spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&live, ask))).unwrap_or_else(|_| fail(PathBuf::new(), "Something went wrong.", false));
            live.say(Tell::Done(done));
            all.lock().unwrap().remove(&live.id);
        });
    }
    // The window has gone, or has nothing more to do. A job that is still running stops cleanly.
    for l in jobs.lock().unwrap().values() {
        l.stop.store(true, Ordering::Relaxed);
        l.heard.notify_all();
    }
    let end = Instant::now() + Duration::from_secs(10);
    while !jobs.lock().unwrap().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn fail(path: PathBuf, text: &str, denied: bool) -> Outcome {
    Outcome { failed: vec![Failure { path, text: text.into(), denied }], ..Default::default() }
}

impl From<fileops::Report> for Outcome {
    fn from(r: fileops::Report) -> Self {
        let failed = r.failed.into_iter().map(|(path, e)| Failure { path, denied: e == Error::Denied, text: e.to_string() }).collect();
        Outcome { done: r.done, merged: r.merged, replaced: r.replaced, skipped: r.skipped, files: r.files, bytes: r.bytes, failed, stopped: r.stopped, ..Default::default() }
    }
}

fn job(l: &Live, ask: Ask) -> Outcome {
    // Every change writes the whole ZIP file anew, so two at once would lose what one of them did.
    let _turn = match &ask {
        Ask::AddToZip { archive, .. } | Ask::ChangeZip { archive, .. } => {
            let path = archive.canonicalize().unwrap_or_else(|_| archive.clone());
            let turn = Turn::wait("changes ZIP", &path, || l.go_on());
            if turn.is_none() && !l.go_on() {
                return Outcome { stopped: true, ..Default::default() };
            }
            turn
        }
        _ => None,
    };
    match ask {
        Ask::Copy { from, to } => fileops::copy(&from, &to, l).into(),
        Ask::Move { from, to } => fileops::move_into(&from, &to, l).into(),
        Ask::CopyPairs(p) => fileops::copy_to(&p, l).into(),
        Ask::MovePairs(p) => fileops::move_to(&p, l).into(),
        Ask::Erase(p) => fileops::erase(&p, l).into(),
        Ask::Bin(p) => {
            let (binned, failed) = fileops::bin::put(&p, l);
            Outcome {
                binned,
                stopped: l.stop.load(Ordering::Relaxed),
                no_bin: failed.iter().any(|f| f.1 == Error::NoBin),
                failed: failed.into_iter().map(|(path, e)| Failure { path, denied: e == Error::Denied, text: e.to_string() }).collect(),
                ..Default::default()
            }
        }
        Ask::Restore(items) => {
            let mut o = Outcome::default();
            for (b, r) in fileops::bin::restore(&items, l) {
                match r {
                    Ok(p) => o.done.push((b.stored, p)),
                    Err(e) => o.failed.push(Failure { path: b.original, denied: e == Error::Denied, text: e.to_string() }),
                }
            }
            o.stopped = l.stop.load(Ordering::Relaxed);
            o
        }
        Ask::Purge(items) => {
            let failed = fileops::bin::purge(&items, l).into_iter().map(|(b, e)| Failure { path: b.original, denied: e == Error::Denied, text: e.to_string() }).collect();
            Outcome { failed, files: items.len() as u64, stopped: l.stop.load(Ordering::Relaxed), ..Default::default() }
        }
        Ask::Compress { from, to, level, password } => compress(l, from, to, level, password),
        Ask::AddToZip { archive, folder, from } => {
            let ctl = archive::Control { cancel: &l.stop, progress: &|a, b, n| l.report(bytes(a, b), n) };
            match archive::add_to_zip(&archive, &folder, &from, archive::Conflict::KeepBoth, &ctl) {
                Ok(new) => Outcome { done: new.paths.into_iter().map(|p| (archive.clone(), p.into())).collect(), skipped: new.links as u64, failed: half_packed(new.changed), ..Default::default() },
                Err(e) => archive_error(archive, e),
            }
        }
        Ask::ChangeZip { archive, change } => {
            let ctl = archive::Control { cancel: &l.stop, progress: &|a, b, n| l.report(bytes(a, b), n) };
            match archive::change_zip(&archive, &change, &ctl) {
                Ok(()) => Outcome { files: 1, ..Default::default() },
                Err(e) => archive_error(archive, e),
            }
        }
        Ask::Inside(file) => {
            let all = archive::list(&file, &archive::Control { cancel: &l.stop, progress: &|_, _, _| {} });
            match all.map(|a| serde_json::to_vec(&a)) {
                Ok(Ok(json)) => {
                    l.out.say_with(l.id, &Tell::Inside, &json);
                    Outcome::default()
                }
                Ok(Err(e)) => fail(file, &e.to_string(), false),
                Err(e) => archive_error(file, e),
            }
        }
        Ask::Extract { archives, inner, to, password } => extract(l, archives, inner, to, password),
        Ask::Convert { from, ext, to, quality, max_side, strip } => {
            let quality = [convert::Quality::Small, convert::Quality::Good, convert::Quality::Best][quality.min(2) as usize];
            convert_all(l, from, &ext, to, convert::Options { quality, max_side, strip_metadata: strip })
        }
        Ask::Combine { from, to, frame_ms } => {
            let into = frame_ms.map_or(convert::Combine::Pdf, |frame_ms| convert::Combine::Gif { frame_ms });
            let ctl = convert::Control { cancel: &l.stop, progress: &|v| l.report(part(v, 0, 1), "") };
            let to = fileops::free_name(&to);
            match convert::combine(&from, into, &to, &convert::Options::default(), &ctl) {
                Ok(()) => Outcome { done: vec![(from.first().cloned().unwrap_or_default(), to)], files: 1, ..Default::default() },
                Err(e) => convert_error(to, e),
            }
        }
        Ask::Split { from, to, every, only } => {
            let ctl = convert::Control { cancel: &l.stop, progress: &|v| l.report(part(v, 0, 1), "") };
            let parts = if only.is_empty() { convert::Parts::Every(every) } else { convert::Parts::Only(only) };
            let new = to.map(|t| fileops::free_name(&t));
            if let Some(Err(e)) = new.as_ref().map(std::fs::create_dir) {
                let e = Error::from(e);
                return fail(from, &e.to_string(), e == Error::Denied);
            }
            let dir = new.as_deref().or(from.parent()).unwrap_or(&from);
            match convert::split(&from, dir, &parts, &ctl) {
                Ok(made) => {
                    let files = made.len() as u64;
                    let done = new.into_iter().chain(made).take(1).map(|p| (from.clone(), p)).collect();
                    Outcome { done, files, ..Default::default() }
                }
                Err(e) => {
                    // The folder was made a moment ago, and only for this.
                    if let Some(d) = &new {
                        let _ = std::fs::remove_dir_all(d);
                    }
                    convert_error(from, e)
                }
            }
        }
        Ask::Rotate { files, turns } => {
            let mut o = Outcome::default();
            let n = files.len() as u64;
            for (i, f) in files.into_iter().enumerate() {
                let ctl = convert::Control { cancel: &l.stop, progress: &|v| l.report(part(v, i as u64, n), "") };
                match convert::rotate(&f, turns, &ctl) {
                    Ok(()) => o.done.push((f.clone(), f)),
                    Err(convert::Error::Cancelled) => o.stopped = true,
                    Err(e) => o.failed.push(Failure { path: f, text: e.to_string(), denied: false }),
                }
            }
            o
        }
        Ask::Keep { files, here } => {
            let mut o = Outcome::default();
            for f in files {
                if l.stop.load(Ordering::Relaxed) {
                    o.stopped = true;
                    break;
                }
                match super::cloud::keep(&f, here) {
                    Ok(()) => o.files += 1,
                    Err(text) => o.failed.push(Failure { path: f, text, denied: false }),
                }
            }
            o
        }
        Ask::Hash(files) => hash_all(l, files),
        Ask::Twins { folder, min } => {
            fileops::twins::find(&folder, min, &l.stop, &|a, b| l.report(bytes(a, b), ""), &mut |s| l.say(Tell::Same { size: s.size, files: s.files }));
            Outcome { stopped: l.stop.load(Ordering::Relaxed), ..Default::default() }
        }
        Ask::Grep { folders, query, text, most } => super::grep::run(&folders, &query, &text, most, &l.stop, &|p, n| l.report(p, n), &|path, line, text| l.say(Tell::Match { path, line, text })),
        Ask::Index { dir, skip, drives, fresh } => {
            if fresh {
                // The first time, someone may be waiting for it.
                unsafe {
                    let _ = SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_END);
                    let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
                }
            }
            let mut last = Instant::now();
            let r = index::update(&index::Options { dir, skip, drives }, &l.stop, &mut |s| {
                if last.elapsed() > Duration::from_millis(150) {
                    last = Instant::now();
                    l.say(Tell::Progress { p: Progress { files: s.files, bytes: s.folders, ..Default::default() }, now: String::new() });
                }
            });
            match r {
                Ok(s) => Outcome { files: s.files, bytes: s.folders, ..Default::default() },
                Err(e) => fail(PathBuf::new(), &Error::from(e).to_string(), false),
            }
        }
        _ => Outcome::default(),
    }
}

fn bytes(done: u64, total: u64) -> Progress {
    Progress { bytes: done, total_bytes: total, ..Default::default() }
}
/// Progress of file `i` out of `n`, `v` of the way through it.
fn part(v: f32, i: u64, n: u64) -> Progress {
    const K: f64 = 1000.0;
    Progress { bytes: ((i as f64 + v.clamp(0.0, 1.0) as f64) * K) as u64, total_bytes: if v < 0.0 && n == 1 { 0 } else { n * K as u64 }, files: i, total_files: n, counting: false }
}

fn archive_error(path: PathBuf, e: archive::Error) -> Outcome {
    match e {
        archive::Error::Password { wrong } => Outcome { password: Some(wrong), ..fail(path, &e.to_string(), false) },
        archive::Error::Cancelled => Outcome { stopped: true, ..Default::default() },
        e => fail(path, &e.to_string(), false),
    }
}
fn convert_error(path: PathBuf, e: convert::Error) -> Outcome {
    match e {
        convert::Error::Cancelled => Outcome { stopped: true, ..Default::default() },
        e => fail(path, &e.to_string(), false),
    }
}

/// Files that are in an archive, but maybe not the way they are now.
fn half_packed(files: Vec<PathBuf>) -> Vec<Failure> {
    const TEXT: &str = "This changed while it was being packed. What is in the archive may not be complete.";
    files.into_iter().map(|path| Failure { path, text: TEXT.into(), denied: false }).collect()
}

/// The format a name ends in, and the name without it.
pub fn format_of(name: &str) -> (archive::Format, &str) {
    let low = name.to_ascii_lowercase();
    // Longest first, so "x.tar.gz" isn't taken for something ending in "gz".
    let mut all = archive::Format::ALL;
    all.sort_by_key(|f| std::cmp::Reverse(f.ext().len()));
    all.into_iter().find(|f| low.ends_with(&format!(".{}", f.ext()))).map(|f| (f, &name[..name.len() - f.ext().len() - 1])).unwrap_or((archive::Format::Zip, name))
}

fn compress(l: &Live, from: Vec<PathBuf>, to: PathBuf, level: u8, password: Option<String>) -> Outcome {
    let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (format, stem) = format_of(&name);
    let level = [archive::Level::Store, archive::Level::Fast, archive::Level::Normal, archive::Level::Smallest][level.min(3) as usize];
    // "x (2).tar.gz" and not "x.tar (2).gz".
    let named = |n: u32| to.with_file_name(if n < 2 { format!("{stem}.{}", format.ext()) } else { format!("{stem} ({n}).{}", format.ext()) });
    let dest = (1..10_000).map(named).find(|p| std::fs::symlink_metadata(p).is_err()).unwrap_or(to);
    let ctl = archive::Control { cancel: &l.stop, progress: &|a, b, n| l.report(bytes(a, b), n) };
    match archive::create(&dest, &from, format, level, password.as_deref().filter(|p| !p.is_empty()), &ctl) {
        Ok(new) => Outcome {
            bytes: std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0),
            done: vec![(from.first().cloned().unwrap_or_default(), dest)],
            files: 1,
            skipped: new.links as u64,
            failed: half_packed(new.changed),
            ..Default::default()
        },
        Err(e) => archive_error(dest, e),
    }
}

fn extract(l: &Live, archives: Vec<PathBuf>, inner: Vec<String>, to: Option<PathBuf>, password: Option<String>) -> Outcome {
    let mut o = Outcome::default();
    let n = archives.len() as u64;
    for (i, a) in archives.into_iter().enumerate() {
        let ctl = archive::Control {
            cancel: &l.stop,
            progress: &|done, total, name| l.report(if n == 1 { bytes(done, total) } else { part(done as f32 / total.max(1) as f32, i as u64, n) }, name),
        };
        let r = match &to {
            Some(dir) => archive::extract(&a, &inner, dir, archive::Conflict::KeepBoth, password.as_deref(), &ctl),
            None => archive::extract_here(&a, password.as_deref(), &ctl),
        };
        match r {
            Ok(got) => {
                o.files += 1;
                o.skipped += got.links as u64;
                o.done.extend(got.paths.into_iter().map(|t| (a.clone(), t)));
            }
            Err(e) => {
                let bad = archive_error(a, e);
                o.failed.extend(bad.failed);
                o.stopped |= bad.stopped;
                // Ask for the password before going on. The window starts the rest again with it.
                if bad.password.is_some() || o.stopped {
                    o.password = bad.password;
                    break;
                }
            }
        }
    }
    o
}

fn convert_all(l: &Live, from: Vec<PathBuf>, ext: &str, to: Option<PathBuf>, options: convert::Options) -> Outcome {
    let tools = convert::Tools::find();
    let mut o = Outcome::default();
    let n = from.len() as u64;
    // Files that are right already only get a copy when there is something else to do to them.
    let leave = options.max_side.is_none() && !options.strip_metadata && !from.iter().all(|f| convert::is_already(f, ext));
    for (i, f) in from.into_iter().enumerate() {
        if leave && convert::is_already(&f, ext) {
            continue;
        }
        if !l.go_on() {
            o.stopped = true;
            break;
        }
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        l.report(part(0.0, i as u64, n), &name);
        let ctl = convert::Control { cancel: &l.stop, progress: &|v| l.report(part(v, i as u64, n), &name) };
        let dir = to.clone().unwrap_or_else(|| f.parent().map(Path::to_path_buf).unwrap_or_default());
        match convert::convert(&f, ext, &dir, &options, &tools, &ctl) {
            Ok(made) => {
                o.files += 1;
                o.skipped += made.links as u64;
                o.done.extend(made.files.into_iter().map(|m| (f.clone(), m)));
            }
            Err(convert::Error::Cancelled) => o.stopped = true,
            Err(e) => o.failed.push(Failure { path: f, text: e.to_string(), denied: false }),
        }
    }
    o
}

/// The checksums people compare, worked out in a single pass over each file.
fn hash_all(l: &Live, files: Vec<PathBuf>) -> Outcome {
    let mut o = Outcome::default();
    let total: u64 = files.iter().filter_map(|f| list::stat(f).ok()).map(|m| m.size).sum();
    let done = AtomicU64::new(0);
    for f in files {
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let r = hash(&f, &l.stop, &|n| l.report(bytes(done.fetch_add(n, Ordering::Relaxed) + n, total), &name));
        match r {
            Ok(Some(sums)) => o.sums.extend(sums.into_iter().map(|(a, v)| (f.clone(), a.to_string(), v))),
            Ok(None) => {
                o.stopped = true;
                break;
            }
            Err(e) => o.failed.push(Failure { path: f, text: Error::from(e).to_string(), denied: false }),
        }
        if l.stop.load(Ordering::Relaxed) {
            o.stopped = true;
            break;
        }
    }
    o
}

struct HashHandle(BCRYPT_HASH_HANDLE);
impl Drop for HashHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyHash(self.0);
        }
    }
}

fn hash(p: &Path, stop: &AtomicBool, step: &dyn Fn(u64)) -> io::Result<Option<Vec<(&'static str, String)>>> {
    let mut f = File::open(wide::literal(p))?;
    let kinds = [("MD5", BCRYPT_MD5_ALG_HANDLE), ("SHA-1", BCRYPT_SHA1_ALG_HANDLE), ("SHA-256", BCRYPT_SHA256_ALG_HANDLE), ("SHA-512", BCRYPT_SHA512_ALG_HANDLE)];
    let bad = || io::Error::other("Windows couldn\u{2019}t work out the checksum.");
    unsafe {
        let mut hs = Vec::new();
        for (name, alg) in kinds {
            let mut h = BCRYPT_HASH_HANDLE::default();
            BCryptCreateHash(alg, &mut h, None, None, 0).ok().map_err(|_| bad())?;
            hs.push((name, HashHandle(h)));
        }
        let mut crc = flate2::Crc::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            crc.update(&buf[..n]);
            for (_, h) in &hs {
                BCryptHashData(h.0, &buf[..n], 0).ok().map_err(|_| bad())?;
            }
            step(n as u64);
        }
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let mut out = vec![("CRC-32", format!("{:08x}", crc.sum()))];
        for (name, h) in &hs {
            let mut v = vec![0u8; match *name { "MD5" => 16, "SHA-1" => 20, "SHA-256" => 32, _ => 64 }];
            BCryptFinishHash(h.0, &mut v, 0).ok().map_err(|_| bad())?;
            out.push((*name, hex(&v)));
        }
        Ok(Some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_match_known_values() {
        let p = std::env::temp_dir().join(format!("hash-test-{}", std::process::id()));
        std::fs::write(&p, b"abc").unwrap();
        let r = hash(&p, &AtomicBool::new(false), &|_| {}).unwrap().unwrap();
        let get = |n: &str| r.iter().find(|x| x.0 == n).unwrap().1.clone();
        assert_eq!(get("CRC-32"), "352441c2");
        assert_eq!(get("MD5"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(get("SHA-1"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(get("SHA-256"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");

        // Stopping mid-file must not produce partial checksums.
        let stop = AtomicBool::new(false);
        assert!(hash(&p, &stop, &|_| stop.store(true, Ordering::Relaxed)).unwrap().is_none());
        std::fs::remove_file(&p).unwrap();

        // Files whose names end in a dot must still hash via literal().
        let dot = std::env::temp_dir().join(format!("hash-dot-{}.", std::process::id()));
        std::fs::write(wide::literal(&dot), b"abc").unwrap();
        let r = hash(&dot, &AtomicBool::new(false), &|_| {}).unwrap().unwrap();
        assert_eq!(r.iter().find(|x| x.0 == "CRC-32").unwrap().1, "352441c2");
        std::fs::remove_file(wide::literal(&dot)).unwrap();
    }

    #[test]
    fn archive_names() {
        assert_eq!(format_of("a.b.tar.gz"), (archive::Format::TarGz, "a.b"));
        assert_eq!(format_of("A.7Z"), (archive::Format::SevenZ, "A"));
        assert_eq!(format_of("plain"), (archive::Format::Zip, "plain"));
    }

    #[test]
    fn progress_of_several_files() {
        assert_eq!(part(0.5, 1, 4).bytes, 1500);
        assert_eq!(part(-1.0, 0, 1).total_bytes, 0, "no telling how far along a single file is");
    }
}
