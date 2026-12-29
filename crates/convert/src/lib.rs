//! Turning files into other kinds of files, with what Windows and installed programs already
//! provide. Nothing here is loaded until someone converts something: it runs in a helper process
//! that exits afterwards.
//!
//! [`routes`] knows which steps lead from one type to another. Each step is one engine turning one
//! file into one or more others inside a private folder, and only finished files leave it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{fs, io};

use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::MoveFileW;
use windows::Win32::System::Com::CoIncrementMTAUsage;

mod bare;
mod canvas;
mod data;
mod docx;
mod font;
mod specimen;
mod html;
mod images;
mod markup;
mod media;
mod office;
mod pdf;
mod peek;
mod programs;
mod routes;
mod rtf;
mod sheet;
mod stream;
mod svg;
mod tags;
mod words;
#[cfg(test)]
mod tests;

pub use data::decode_text;
pub use images::{look, Look};
pub use media::play;
pub use peek::{peek, How, Peek, Said, Sheet, Text};
pub use specimen::font_sample;
pub use words::words;
use routes::{Engine, Step};

pub type Result<T> = std::result::Result<T, Error>;

/// Shown to people, so the text is plain and complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The file is damaged, protected, or not what its name says.
    Unreadable(String),
    /// A program this conversion needs isn't installed. Says which.
    Missing(String),
    Unsupported,
    DiskFull,
    Cancelled,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unreadable(m) | Error::Missing(m) | Error::Other(m) => f.write_str(m),
            Error::Unsupported => f.write_str("There's no way to convert between these two types."),
            Error::DiskFull => f.write_str("There isn't enough free space."),
            Error::Cancelled => f.write_str("Cancelled."),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        match e.raw_os_error() {
            Some(112 | 39) => Error::DiskFull,
            Some(32 | 33) => Error::Other("Another program is using this file.".into()),
            Some(5) => Error::Other("You don't have permission to do this here.".into()),
            _ => Error::Other(e.to_string()),
        }
    }
}

impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        match e.code().0 as u32 {
            0x8007_0070 => Error::DiskFull,
            0x8007_0020 => Error::Other("Another program is using this file.".into()),
            _ => bad(),
        }
    }
}

fn bad() -> Error {
    Error::Unreadable("This file is damaged, protected, or not what its name says.".into())
}

/// Something a file can become.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Lower case, without a dot. Also names the target in [`convert`].
    pub ext: &'static str,
    /// "PDF document"
    pub label: &'static str,
    /// The program that does the work when it isn't Windows itself, such as "Microsoft Word".
    pub with: Option<&'static str>,
    /// Shown first. The two or three targets most people want.
    pub common: bool,
    /// Whether [`Options::quality`] changes anything.
    pub has_quality: bool,
    /// What all of them are already. They only get smaller, or lose their details.
    pub again: bool,
}

/// What this PC can convert with. Looking only reads the registry and checks a few paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tools {
    pub word: bool,
    pub excel: bool,
    pub powerpoint: bool,
    pub libreoffice: Option<PathBuf>,
    pub edge: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    /// Image types Windows can read once their extension from the Store is there.
    pub webp: bool,
    pub heic: bool,
    pub avif: bool,
    pub raw: bool,
}

impl Tools {
    pub fn find() -> Self {
        programs::find()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    Small,
    #[default]
    Good,
    Best,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub quality: Quality,
    /// Images and videos: shrink so the longer side is at most this many pixels.
    pub max_side: Option<u32>,
    /// Drop location, camera and author details from images.
    pub strip_metadata: bool,
}

/// Connects a running job to whoever started it.
pub struct Control<'a> {
    pub cancel: &'a AtomicBool,
    /// 0 to 1, or below 0 when there is no telling how far along it is.
    pub progress: &'a (dyn Fn(f32) + Sync),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combine {
    /// Images and PDFs, in the given order, one page after another.
    Pdf,
    /// Images as frames.
    Gif { frame_ms: u32 },
}

/// Starts the Windows Runtime for all threads and leaves it running. Taking it down after each
/// conversion, with others going on, can leave a process that never exits.
fn runtime() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

/// A folder of our own next to the result, so the finished file only has to be renamed.
struct Temp(PathBuf);
impl Temp {
    fn new(dir: &Path) -> Result<Self> {
        use windows::Win32::Security::Cryptography::*;
        let mut bytes = [0; 8];
        unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok()? }
        let p = std::path::absolute(dir)?.join(format!(".converting-{:016x}", u64::from_le_bytes(bytes)));
        fs::create_dir(&p)?;
        Ok(Self(p))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        // A program that was just stopped can hold on to its files for a moment.
        for _ in 0..20 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

fn parent(p: &Path) -> &Path {
    p.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

/// A file on its way, and what to add to its name when there are several.
struct Piece {
    path: PathBuf,
    note: String,
    /// See [`Made`].
    links: usize,
}
impl From<PathBuf> for Piece {
    fn from(path: PathBuf) -> Self {
        Self { path, note: String::new(), links: 0 }
    }
}

/// What came out of a conversion.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Made {
    pub files: Vec<PathBuf>,
    /// How many links from an archive are missing in the new one.
    pub links: usize,
}

/// The type a file has by its name, in the spelling used here.
fn ext_of(p: &Path) -> Result<String> {
    let name = p.file_name().and_then(|v| v.to_str()).ok_or_else(bad)?.to_lowercase();
    for e in ["tar.gz", "tar.xz", "tar.zst", "tar.bz2"] {
        if name.ends_with(&format!(".{e}")) {
            return Ok(e.into());
        }
    }
    Ok(routes::normal(p.extension().and_then(|v| v.to_str()).ok_or(Error::Unsupported)?))
}

/// Whether a file is of the type with this extension, however it is spelled.
pub fn is_already(p: &Path, ext: &str) -> bool {
    ext_of(p).is_ok_and(|e| e == routes::normal(ext))
}

/// What files with these extensions can all become, the most useful first.
pub fn targets(exts: &[&str], tools: &Tools) -> Vec<Target> {
    routes::targets(exts, tools)
}

fn archive_error(e: archive::Error) -> Error {
    match e {
        archive::Error::Cancelled => Error::Cancelled,
        archive::Error::DiskFull => Error::DiskFull,
        archive::Error::Password { .. } => Error::Unreadable("This archive has a password. Extract it first.".into()),
        _ => Error::Unreadable(e.to_string()),
    }
}

fn repack(src: &Path, dir: &Path, out: &Path, to: &str, c: &Control) -> Result<usize> {
    let quiet = archive::Control { cancel: c.cancel, progress: &|_, _, _| {} };
    let unpacked = dir.join("unpacked");
    fs::create_dir_all(&unpacked)?;
    let files = archive::extract(src, &[], &unpacked, archive::Conflict::KeepBoth, None, &quiet).map_err(archive_error)?;
    let format = archive::Format::ALL.into_iter().find(|f| f.ext() == to).ok_or(Error::Unsupported)?;
    let new = archive::create(out, &files.paths, format, archive::Level::Normal, None, &quiet).map_err(archive_error)?;
    Ok(files.links + new.links)
}

/// Converts a file and returns what was made. Never touches the source or replaces anything.
pub fn convert(source: &Path, ext: &str, dest_dir: &Path, options: &Options, tools: &Tools, c: &Control) -> Result<Made> {
    c.check()?;
    let from = ext_of(source)?;
    let to = routes::normal(ext);
    let route = routes::route(&from, &to, tools).ok_or(Error::Unsupported)?;
    if fs::metadata(source)?.len() == 0 {
        // Every reader would call it damaged.
        return Err(Error::Other("This file is empty, so there is nothing to convert.".into()));
    }
    runtime();
    let temp = Temp::new(dest_dir)?;
    let mut files: Vec<Piece> = vec![std::path::absolute(source)?.into()];
    let mut kind: &str = &from;
    for (i, step) in route.iter().enumerate() {
        let mut next = Vec::new();
        for (j, piece) in files.iter().enumerate() {
            c.check()?;
            let dir = temp.0.join(format!("{i}-{j}"));
            fs::create_dir(&dir)?;
            // Every step gets an equal part of the bar, and every file an equal part of its step.
            let (steps, count) = (route.len() as f32, files.len() as f32);
            let progress = |p: f32| {
                let known = p >= 0.0 || steps * count > 1.0;
                (c.progress)(if known { (i as f32 + (j as f32 + p.clamp(0.0, 1.0)) / count) / steps } else { -1.0 })
            };
            let inner = Control { cancel: c.cancel, progress: &progress };
            let mut made = run(step, &piece.path, kind, &dir, options, tools, &inner)?;
            for m in &mut made {
                if m.note.is_empty() {
                    m.note = piece.note.clone();
                }
                m.links += piece.links;
            }
            next.extend(made);
        }
        files = next;
        kind = step.to;
    }
    c.check()?;
    if files.is_empty() || files.iter().any(|p| !p.path.is_file()) {
        return Err(bad());
    }
    let name = source.file_name().and_then(|s| s.to_str()).ok_or_else(bad)?;
    // The name may spell the type differently from us, as in "jpeg" for "jpg".
    let stem = if name.to_ascii_lowercase().ends_with(&format!(".{from}")) {
        &name[..name.len() - from.len() - 1]
    } else {
        source.file_stem().and_then(|s| s.to_str()).ok_or_else(bad)?
    };
    let mut made: Vec<PathBuf> = Vec::new();
    for p in &files {
        let name = if files.len() > 1 {
            format!("{stem} - {}", p.note)
        } else if from == to {
            // The name says what is different.
            let side = |p: &Path| if to == "mp4" { media::longest(p) } else { images::longest(p) };
            match (side(source), side(&p.path)) {
                (Some(old), Some(new)) if new < old => format!("{stem} - {new}px"),
                _ if options.quality == Quality::Best || to == "png" => format!("{stem} - copy"),
                _ => format!("{stem} - smaller"),
            }
        } else {
            stem.to_owned()
        };
        match publish(&p.path, dest_dir, &name, &to) {
            Ok(at) => made.push(at),
            Err(e) => {
                made.iter().for_each(|p| {
                    let _ = fs::remove_file(p);
                });
                return Err(e);
            }
        }
    }
    (c.progress)(1.0);
    Ok(Made { files: made, links: files.iter().map(|p| p.links).sum() })
}

/// Moves a finished file to where it belongs, under a name nothing else has.
fn publish(from: &Path, dir: &Path, name: &str, ext: &str) -> Result<PathBuf> {
    for n in 1..10_000 {
        let at = dir.join(if n == 1 { format!("{name}.{ext}") } else { format!("{name} ({n}).{ext}") });
        if fs::symlink_metadata(&at).is_ok() {
            continue;
        }
        // Fails when something else has just taken the name, and doesn't replace it.
        match unsafe { MoveFileW(&HSTRING::from(from.as_os_str()), &HSTRING::from(at.as_os_str())) } {
            Ok(()) => return Ok(at),
            Err(_) if fs::symlink_metadata(&at).is_ok() => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::Other("There are too many files with this name.".into()))
}

fn run(step: &Step, src: &Path, from: &str, dir: &Path, o: &Options, t: &Tools, c: &Control) -> Result<Vec<Piece>> {
    let to = step.to;
    let out = dir.join(format!("result.{to}"));
    match step.engine {
        Engine::Data => return data::convert(src, from, dir, to, c),
        Engine::Pages => return images::pages(src, dir, to, o, c),
        Engine::Image => return images::convert(src, dir, to, o, c),
        Engine::Svg => svg::convert(src, &out, o)?,
        Engine::Text => {
            let text = words::words(src, usize::MAX, &|| c.check().is_err());
            c.check()?;
            let text = text.ok_or_else(bad)?;
            if text.trim().is_empty() {
                return Err(Error::Unreadable("There's no text in here. It may be a scan, which is only a picture of text.".into()));
            }
            fs::write(&out, text.replace("\r\n", "\n").replace('\n', "\r\n"))?;
        }
        Engine::Font => font::convert(src, &out, to)?,
        Engine::Archive => {
            let links = repack(src, dir, &out, to, c)?;
            return Ok(vec![Piece { links, ..out.into() }]);
        }
        Engine::Media => media::convert(src, &out, to, o, c)?,
        Engine::Web => programs::edge(src, dir, &out, t, c)?,
        Engine::Ffmpeg => programs::ffmpeg(src, from, &out, to, o, t, c)?,
        Engine::Word | Engine::Excel | Engine::PowerPoint => office::convert(step.engine, src, &out, to, c)?,
        Engine::Libre => programs::libreoffice(src, dir, &out, to, t, c)?,
    }
    Ok(vec![out.into()])
}

/// An empty Excel workbook. Excel, unlike Word, refuses to open an empty file.
pub fn blank_workbook() -> Vec<u8> {
    let c = Control { cancel: &AtomicBool::new(false), progress: &|_| {} };
    sheet::workbook(&Vec::new(), &c).unwrap_or_default()
}

/// Makes one file out of several.
pub fn combine(sources: &[PathBuf], into: Combine, dest: &Path, options: &Options, c: &Control) -> Result<()> {
    c.check()?;
    if sources.is_empty() {
        return Err(Error::Unsupported);
    }
    runtime();
    let temp = Temp::new(parent(dest))?;
    let out = temp.0.join("result");
    match into {
        Combine::Gif { frame_ms } => images::animate(sources, frame_ms, &out, options, c)?,
        Combine::Pdf => {
            let mut doc = pdf::Writer::new(&out)?;
            for (i, p) in sources.iter().enumerate() {
                c.check()?;
                if ext_of(p)? == "pdf" {
                    doc.append(&fs::read(p)?)?;
                } else {
                    images::page(p, &mut doc, options)?;
                }
                (c.progress)((i + 1) as f32 / sources.len() as f32);
            }
            doc.finish()?;
        }
    }
    c.check()?;
    unsafe { MoveFileW(&HSTRING::from(out.as_os_str()), &HSTRING::from(dest.as_os_str())) }?;
    Ok(())
}

/// How to take a PDF apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parts {
    /// Files with this many pages each.
    Every(usize),
    /// One file with only these pages, counted from zero.
    Only(Vec<usize>),
}

/// Reads "1-3, 7, 10-" as pages counted from zero. None when it says nothing, or names a page that
/// isn't there.
pub fn page_list(text: &str, count: usize) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for part in text.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        let one = |s: &str| s.trim().parse::<usize>().ok().filter(|n| (1..=count).contains(n));
        match part.split_once(['-', '\u{2013}']) {
            None => out.push(one(part)? - 1),
            Some((a, b)) => {
                let a = if a.trim().is_empty() { 1 } else { one(a)? };
                let b = if b.trim().is_empty() { count } else { one(b)? };
                if b == 0 || a.abs_diff(b) >= 100_000usize.saturating_sub(out.len()) {
                    return None;
                }
                if a <= b { out.extend(a - 1..b) } else { out.extend((b - 1..a).rev()) }
            }
        }
        if out.len() > 100_000 {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Pages the way people write them: "2", or "1-3, 7".
fn page_names(pages: &[usize], digits: usize) -> String {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &p in pages {
        match runs.last_mut() {
            Some(r) if r.1 + 1 == p => r.1 = p,
            _ => runs.push((p, p)),
        }
    }
    let name = |&(a, b): &(usize, usize)| if a == b { format!("{:0digits$}", a + 1) } else { format!("{:0digits$}-{:0digits$}", a + 1, b + 1) };
    let text = runs.iter().map(name).collect::<Vec<_>>().join(", ");
    match pages.len() {
        1 => format!("page {text}"),
        _ if text.len() > 40 => format!("{} pages", pages.len()),
        _ => format!("pages {text}"),
    }
}

/// Writes pages of a PDF to files of their own.
pub fn split(source: &Path, dest_dir: &Path, parts: &Parts, c: &Control) -> Result<Vec<PathBuf>> {
    let bytes = fs::read(source)?;
    let stem = source.file_stem().and_then(|s| s.to_str()).ok_or_else(bad)?;
    let temp = Temp::new(dest_dir)?;
    let doc = pdf::Reader::open(&bytes)?;
    let count = doc.pages().len();
    let all: Vec<usize> = (0..count).collect();
    let (files, digits): (Vec<&[usize]>, usize) = match parts {
        Parts::Every(n) => (all.chunks((*n).max(1)).collect(), count.to_string().len().max(2)),
        Parts::Only(v) if !v.is_empty() && v.iter().all(|&p| p < count) => (vec![v], 1),
        Parts::Only(_) => return Err(Error::Unsupported),
    };
    for (i, pages) in files.iter().enumerate() {
        c.check()?;
        let out = temp.0.join(format!("{i}"));
        let mut w = pdf::Writer::new(&out)?;
        w.append_pages(&doc, pages)?;
        w.finish()?;
        (c.progress)((i + 1) as f32 / files.len() as f32);
    }
    c.check()?;
    let mut made = Vec::new();
    for (i, pages) in files.iter().enumerate() {
        let out = temp.0.join(format!("{i}"));
        match publish(&out, dest_dir, &format!("{stem} - {}", page_names(pages, digits)), "pdf") {
            Ok(at) => made.push(at),
            Err(e) => {
                for p in made {
                    let _ = fs::remove_file(p);
                }
                return Err(e);
            }
        }
    }
    Ok(made)
}

fn page_note(i: usize, count: usize) -> String {
    let digits = count.to_string().len().max(2);
    format!("page {:0digits$}", i + 1)
}

/// Turns an image in place, without losing quality where the format allows it.
pub fn rotate(image: &Path, quarter_turns: u8, c: &Control) -> Result<()> {
    c.check()?;
    if quarter_turns.is_multiple_of(4) {
        return Ok(());
    }
    runtime();
    let temp = Temp::new(parent(image))?;
    let out = temp.0.join("turned");
    // Don't replace a picture that someone is still saving.
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
    let original = fs::File::options().read(true).share_mode(FILE_SHARE_READ.0).open(image)?;
    images::rotate(image, quarter_turns % 4, &out, c)?;
    c.check()?;
    drop(original);
    // Keeps the file's own date of creation and its other details.
    let done = archive::swap(image, &out, &temp.0.join("before"));
    if done.is_err() && !image.exists() {
        // The picture is in there, so it has to stay.
        let dir = std::mem::ManuallyDrop::new(temp);
        return Err(Error::Other(format!("Another program got in the way. The picture is in the folder \u{201c}{}\u{201d} now.", dir.0.display())));
    }
    Ok(done?)
}
