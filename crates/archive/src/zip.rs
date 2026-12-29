//! ZIP files: the list at the end of them, unpacking one file of it, and writing new ones.

use super::*;
use crypto::{Aes, Legacy};
use flate2::Crc;
use std::io::{BufReader, BufWriter};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime};
const MAX: u64 = u32::MAX as u64;
fn num<const N: usize>(data: &[u8], pos: usize) -> Result<[u8; N]> {
    data.get(pos..)
        .and_then(|s| s.get(..N))
        .and_then(|v| v.try_into().ok())
        .ok_or_else(bad)
}
fn u16at(d: &[u8], p: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(num(d, p)?))
}
fn u32at(d: &[u8], p: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(num(d, p)?))
}
fn u64at(d: &[u8], p: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(num(d, p)?))
}
fn w16(b: &mut Vec<u8>, v: u16) {
    b.extend(v.to_le_bytes())
}
fn w32(b: &mut Vec<u8>, v: u32) {
    b.extend(v.to_le_bytes())
}
fn w64(b: &mut Vec<u8>, v: u64) {
    b.extend(v.to_le_bytes())
}
/// The text of a name. Macs write UTF-8 without saying so, and old programs the code page of
/// wherever they ran, which nobody can know. Explorer takes the one of this PC then.
pub(super) fn name(data: &[u8], utf8: bool) -> String {
    if let Ok(s) = std::str::from_utf8(data) {
        return s.into();
    }
    let mut out = vec![0; data.len()];
    let n = if utf8 { 0 } else { unsafe { MultiByteToWideChar(CP_OEMCP, Default::default(), data, Some(&mut out)) } };
    if n > 0 { String::from_utf16_lossy(&out[..n as usize]) } else { String::from_utf8_lossy(data).into() }
}
/// Seconds from 1601, where Windows starts to count, to 1970.
const SINCE_1601: i64 = 11_644_473_600;
/// The time as the clock on the wall shows it, in steps of two seconds. That is what ZIP files have.
fn dos(ts: i64) -> u32 {
    let t = ts.saturating_add(SINCE_1601).saturating_mul(10_000_000);
    let t = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    let (mut utc, mut here) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let known = unsafe { FileTimeToSystemTime(&t, &mut utc).is_ok() && SystemTimeToTzSpecificLocalTime(None, &utc, &mut here).is_ok() };
    if ts <= 0 || !known || !(1980..2108).contains(&here.wYear) {
        return NO_DATE;
    }
    (here.wYear as u32 - 1980) << 25 | (here.wMonth as u32) << 21 | (here.wDay as u32) << 16 | (here.wHour as u32) << 11 | (here.wMinute as u32) << 5 | here.wSecond as u32 / 2
}
/// The first moment there is. Programs that don't know a time, or don't want to tell, write this.
const NO_DATE: u32 = 0x0021_0000;
fn unix(d: u32) -> i64 {
    let part = |shift: u32, bits: u32| (d >> shift & ((1 << bits) - 1)) as u16;
    let here = SYSTEMTIME { wYear: part(25, 7) + 1980, wMonth: part(21, 4), wDay: part(16, 5), wHour: part(11, 5), wMinute: part(5, 6), wSecond: part(0, 5) * 2, ..Default::default() };
    let (mut utc, mut t) = (SYSTEMTIME::default(), FILETIME::default());
    if d <= NO_DATE || unsafe { TzSpecificLocalTimeToSystemTime(None, &here, &mut utc).and_then(|_| SystemTimeToFileTime(&utc, &mut t)) }.is_err() {
        return 0;
    }
    ticks((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64)
}
fn ticks(t: u64) -> i64 {
    ((t / 10_000_000) as i64 - SINCE_1601).max(0)
}
pub struct Record {
    pub entry: Entry,
    /// Leads somewhere else. That only makes sense where the archive was made.
    pub link: bool,
    flags: u16,
    method: u16,
    /// Where it starts in the file, and where everything has to have ended.
    offset: u64,
    limit: u64,
    crc: u32,
    stamp: u32,
    aes: Option<(u16, usize)>,
    raw: Vec<u8>,
}
impl Record {
    pub fn supported(&self) -> bool {
        matches!(self.method, 0 | 8 | 9) && self.flags & 0x40 == 0
    }
}
/// The list of everything in the file.
struct Directory {
    count: u64,
    start: u64,
    len: u64,
    /// How much is in front of the archive that isn't part of it, like the program that unpacks it.
    /// Nothing in the archive counts it.
    shift: u64,
    /// What somebody wrote about the whole archive.
    comment: Vec<u8>,
}
fn directory(f: &mut File) -> Result<Directory> {
    let size = f.metadata()?.len();
    let n = size.min(65557);
    let mut tail = vec![0; n as usize];
    f.rewind()?;
    let mut sig = [0; 2];
    let zip = f.read_exact(&mut sig).is_ok() && &sig == b"PK";
    f.seek(SeekFrom::Start(size - n))?;
    f.read_exact(&mut tail)?;
    // There is a comment after it, and sometimes something that doesn't belong there. Only a file
    // that starts like a ZIP can have that, because others can have a ZIP in them.
    let at = |i: usize, exact: bool| {
        let end = tail[i..].starts_with(b"PK\x05\x06").then(|| u16at(&tail, i + 20).ok()).flatten().map(|c| i + 22 + c as usize);
        end.is_some_and(|e| e == tail.len() || !exact && e < tail.len())
    };
    let pos = (0..tail.len()).rev().find(|i| at(*i, true)).or_else(|| (0..tail.len()).rev().find(|i| zip && at(*i, false))).ok_or_else(bad)?;
    let end = &tail[pos..];
    let parts = || Error::Unreadable("This archive is in several parts. Only archives in one piece can be opened.".into());
    if !matches!(u32at(end, 4)?, 0 | u32::MAX) || u16at(end, 8)? != u16at(end, 10)? {
        return Err(parts());
    }
    let comment = end[22..22 + u16at(end, 20)? as usize].to_vec();
    let mut d = Directory { count: u16at(end, 10)? as u64, len: u32at(end, 12)? as u64, start: u32at(end, 16)? as u64, shift: 0, comment };
    let mut end = size - n + pos as u64;
    if let Some(place) = end.checked_sub(20) {
        let mut loc = [0; 20];
        f.seek(SeekFrom::Start(place))?;
        f.read_exact(&mut loc)?;
        if loc.starts_with(b"PK\x06\x07") {
            let mut large = None;
            for at in [Some(u64at(&loc, 8)?), place.checked_sub(56)].into_iter().flatten().filter(|a| *a <= size) {
                let mut h = [0; 56];
                f.seek(SeekFrom::Start(at))?;
                if f.read_exact(&mut h).is_ok() && h.starts_with(b"PK\x06\x06") {
                    large = Some((at, h));
                    break;
                }
            }
            let (at, h) = large.ok_or_else(bad)?;
            if u64at(&h, 16)? != 0 || u64at(&h, 24)? != u64at(&h, 32)? {
                return Err(parts());
            }
            (d.count, d.len, d.start) = (u64at(&h, 32)?, u64at(&h, 40)?, u64at(&h, 48)?);
            end = at
        }
    }
    if d.count > 0 {
        let mut sig = [0; 4];
        f.seek(SeekFrom::Start(d.start))?;
        if f.read_exact(&mut sig).is_err() || &sig != b"PK\x01\x02" {
            let start = end.checked_sub(d.len).ok_or_else(bad)?;
            d.shift = start.checked_sub(d.start).ok_or_else(bad)?;
            d.start = start
        }
    }
    if d.count > 1_000_000 || d.len > 512 << 20 || d.count > d.len / 46 || d.start.checked_add(d.len).is_none_or(|e| e > size) {
        return Err(bad());
    }
    Ok(d)
}
/// Whether there is a ZIP in this file, whatever it is called.
pub fn is(f: &mut File) -> bool {
    directory(f).is_ok()
}
pub fn has_prefix(f: &mut File) -> Result<bool> {
    Ok(directory(f)?.shift != 0)
}
pub fn read(f: &mut File, ctl: &Control) -> Result<Vec<Record>> {
    let d = directory(f)?;
    f.seek(SeekFrom::Start(d.start))?;
    let mut r = BufReader::with_capacity(1 << 16, f.take(d.len));
    let mut records = Vec::with_capacity(d.count as usize);
    // Asking for the difference to UTC takes a while, and it is the same for a whole hour.
    let mut hours: HashMap<u32, i64> = HashMap::new();
    for _ in 0..d.count {
        ctl.check()?;
        let mut raw = vec![0; 46];
        r.read_exact(&mut raw)?;
        if !raw.starts_with(b"PK\x01\x02") {
            return Err(bad());
        }
        let name_len = u16at(&raw, 28)? as usize;
        let extra_len = u16at(&raw, 30)? as usize;
        let comment = u16at(&raw, 32)? as usize;
        raw.resize(46 + name_len + extra_len + comment, 0);
        r.read_exact(&mut raw[46..])?;
        let flags = u16at(&raw, 8)?;
        let mut method = u16at(&raw, 10)?;
        let stamp = u32at(&raw, 12)?;
        let crc = u32at(&raw, 16)?;
        let mut packed = u32at(&raw, 20)? as u64;
        let mut size = u32at(&raw, 24)? as u64;
        let mut offset = u32at(&raw, 42)? as u64;
        let attr = u32at(&raw, 38)?;
        // Only Linux and Macs say there what kind of file it is.
        let kind = if matches!(raw[5], 3 | 19) { attr >> 16 & 0xf000 } else { 0 };
        let link = !matches!(kind, 0 | 0x4000 | 0x8000) || kind == 0 && attr & 0x400 != 0;
        let mut name = name(&raw[46..46 + name_len], flags & 2048 != 0);
        let mut modified = None;
        let mut aes = None;
        let mut rest = &raw[46 + name_len..46 + name_len + extra_len];
        while rest.len() >= 4 {
            let n = u16at(rest, 2)? as usize;
            // Some programs fill this up with whatever is at hand.
            let Some(data) = rest.get(4..4 + n) else { break };
            let tag = u16at(rest, 0)?;
            rest = &rest[4 + n..];
            match tag {
                1 => {
                    let mut i = 0;
                    for v in [&mut size, &mut packed, &mut offset] {
                        if *v == MAX {
                            *v = u64at(data, i)?;
                            i += 8
                        }
                    }
                }
                0x000a if n >= 32 && u16at(data, 4)? == 1 => modified = Some(ticks(u64at(data, 8)?)),
                0x5455 if n >= 5 && data[0] & 1 != 0 => modified = Some(u32at(data, 1)? as i64),
                0x7075 if n > 5 => {
                    // The name in UTF-8, for a file whose name was written some other way.
                    let mut same = Crc::new();
                    same.update(&raw[46..46 + name_len]);
                    if let Some(s) = std::str::from_utf8(&data[5..]).ok().filter(|_| u32at(data, 1).is_ok_and(|c| c == same.sum())) {
                        name = s.into()
                    }
                }
                0x9901 if n == 7 && method == 99 && flags & 1 != 0 => {
                    let salt = match data[4] {
                        1 => 8,
                        2 => 12,
                        3 => 16,
                        _ => continue,
                    };
                    aes = Some((u16at(data, 0)?, salt));
                    method = u16at(data, 5)?
                }
                _ => {}
            }
        }
        let modified = modified.unwrap_or_else(|| {
            let hour = hours.entry(stamp >> 11).or_insert_with(|| unix(stamp >> 11 << 11 | u32::from(stamp >> 11 == NO_DATE >> 11)));
            if stamp == NO_DATE || *hour == 0 { 0 } else { *hour + (stamp >> 5 & 63) as i64 * 60 + (stamp & 31) as i64 * 2 }
        });
        let is_dir = name.ends_with(['/', '\\']) || kind == 0x4000 || attr & 16 != 0 && size == 0;
        let entry = Entry { path: clean(&name)?, is_dir, size: if is_dir { 0 } else { size }, packed: Some(packed), modified, encrypted: flags & 1 != 0 };
        let offset = offset.checked_add(d.shift).ok_or_else(bad)?;
        records.push(Record { entry, link, flags, method, offset, limit: d.start, stamp, crc, aes, raw })
    }
    Ok(records)
}
enum Cipher {
    Plain,
    Old(Legacy),
    Aes(Aes),
}
struct Input<'a> {
    file: &'a mut File,
    left: u64,
    cipher: Cipher,
}
impl Read for Input<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.left.min(b.len() as u64) as usize;
        if n == 0 {
            return Ok(0);
        }
        self.file.read_exact(&mut b[..n])?;
        self.left -= n as u64;
        match &mut self.cipher {
            Cipher::Plain => {}
            Cipher::Old(k) => k.decrypt(&mut b[..n]),
            Cipher::Aes(k) => k
                .crypt(&mut b[..n], false)
                .map_err(|_| io::ErrorKind::InvalidData)?,
        }
        Ok(n)
    }
}
pub fn extract(f: &mut File, r: &Record, password: Option<&str>, w: &mut File, meter: &Meter) -> Result<()> {
    let name = r.entry.path.rsplit('/').next().unwrap_or_default();
    let damaged = || Error::Unreadable(format!("\u{201c}{name}\u{201d} is damaged in this archive."));
    f.seek(SeekFrom::Start(r.offset))?;
    // Only the lengths matter here. Everything else was in the list, and that is what counts.
    let mut local = [0; 30];
    if f.read_exact(&mut local).is_err() || !local.starts_with(b"PK\x03\x04") {
        return Err(damaged());
    }
    let pos = f.seek(SeekFrom::Current(u16at(&local, 26)? as i64 + u16at(&local, 28)? as i64))?;
    let mut left = r.entry.packed.unwrap_or(0);
    if pos.checked_add(left).is_none_or(|e| e > r.limit) {
        return Err(damaged());
    }
    let cipher = if r.entry.encrypted {
        let pass = password.ok_or(Error::Password { wrong: false })?;
        if let Some((_, len)) = r.aes {
            left = left.checked_sub(len as u64 + 12).ok_or_else(damaged)?;
            Cipher::Aes(Aes::open(f, pass, len)?)
        } else {
            left = left.checked_sub(12).ok_or_else(damaged)?;
            let check = if r.flags & 8 == 0 { r.crc >> 24 } else { r.stamp >> 8 };
            Cipher::Old(Legacy::open(f, pass, check as u8)?)
        }
    } else {
        Cipher::Plain
    };
    let failure = || if r.entry.encrypted { Error::Password { wrong: true } } else { damaged() };
    let mut input = Input { file: f, left, cipher };
    let mut crc = Crc::new();
    let mut done = 0u64;
    let mut buf = vec![0; 65536];
    {
        let mut src: Box<dyn Read + '_> = match r.method {
            8 => Box::new(flate2::read::DeflateDecoder::new(&mut input)),
            9 => Box::new(inflate64::Inflate64::new(BufReader::new(&mut input))),
            _ => Box::new(&mut input),
        };
        loop {
            let n = src.read(&mut buf).map_err(|_| failure())?;
            if n == 0 {
                break;
            }
            done += n as u64;
            if done > r.entry.size {
                return Err(failure());
            }
            w.write_all(&buf[..n])?;
            crc.update(&buf[..n]);
            meter.step(n as u64, name)?;
        }
    }
    if done != r.entry.size {
        return Err(failure());
    }
    // Whether it is all right depends on everything that was packed.
    io::copy(&mut input, &mut io::sink())?;
    if let Cipher::Aes(k) = input.cipher {
        k.verify(input.file)?
    }
    if !matches!(r.aes, Some((2, _))) && r.crc != crc.sum() {
        return Err(failure());
    }
    Ok(())
}

const BLOCK: u64 = 1 << 20;
fn method(e: &Entry, level: Level) -> u16 {
    // Packed already. Doing it again only takes time.
    const PACKED: &str = " 7z aac apk avif br bz2 cab cbr cbz docm docx epub flac gif gz heic jar jfif jpeg jpg lz4 m4a m4v mkv mov mp3 mp4 msix nupkg odp ods odt ogg opus png pptm pptx rar tgz txz vsdx webm webp whl wma wmv woff woff2 xlsm xlsx xpi xz zip zst ";
    let packed = e.path.rsplit_once('.').is_some_and(|(_, ext)| ext.len() < 6 && PACKED.contains(&format!(" {} ", ext.to_ascii_lowercase())));
    if e.is_dir || level == Level::Store || e.size == 0 || packed { 0 } else { 8 }
}
struct Block {
    bytes: Vec<u8>,
    crc: Crc,
    method: u16,
    last: bool,
}
fn compress(s: &Source, offset: u64, level: Level) -> Result<Block> {
    let n = (s.entry.size - offset).min(BLOCK) as usize;
    let last = offset + n as u64 == s.entry.size;
    let mut bytes = vec![0; n];
    if n > 0 {
        let read = File::open(&s.path).and_then(|mut f| {
            if offset > 0 {
                f.seek(SeekFrom::Start(offset))?;
            }
            f.read_exact(&mut bytes)
        });
        read.map_err(|e| if e.kind() == io::ErrorKind::UnexpectedEof { changed(&s.path) } else { reading(&s.path, e) })?
    }
    let mut crc = Crc::new();
    crc.update(&bytes);
    let mut method = method(&s.entry, level);
    if method == 8 {
        let small = blocks::deflate(&bytes, level, last);
        // It may not have been worth it. That can only be changed when this is all of the file.
        if small.len() >= n && last && offset == 0 {
            method = 0
        } else {
            bytes = small
        }
    }
    Ok(Block { bytes, crc, method, last })
}
struct Header<'a> {
    entry: &'a Entry,
    method: u16,
    encrypted: bool,
    offset: u64,
    packed: u64,
    crc: u32,
}
impl Header<'_> {
    fn bytes(&self, central: bool) -> Result<Vec<u8>> {
        let e = self.entry;
        let mut name = e.path.clone();
        if e.is_dir {
            name.push('/')
        }
        let large = e.size >= MAX - 16 * 1024 * 1024 || self.packed >= MAX;
        let big_offset = central && self.offset >= MAX;
        let mut extra = vec![];
        if large || big_offset {
            w16(&mut extra, 1);
            w16(&mut extra, 16 * large as u16 + 8 * big_offset as u16);
            if large {
                w64(&mut extra, e.size);
                w64(&mut extra, self.packed)
            }
            if big_offset {
                w64(&mut extra, self.offset)
            }
        }
        if self.encrypted {
            w16(&mut extra, 0x9901);
            w16(&mut extra, 7);
            extra.extend(b"\x02\x00AE\x03");
            w16(&mut extra, self.method)
        }
        if let Ok(t) = u32::try_from(e.modified) {
            w16(&mut extra, 0x5455);
            w16(&mut extra, 5);
            extra.push(1);
            w32(&mut extra, t)
        }
        let mut b = vec![];
        if central {
            w32(&mut b, 0x02014b50);
            w16(&mut b, 45)
        } else {
            w32(&mut b, 0x04034b50)
        }
        w16(
            &mut b,
            if self.encrypted {
                51
            } else if large || big_offset {
                45
            } else {
                20
            },
        );
        w16(&mut b, 0x800 + self.encrypted as u16);
        w16(&mut b, if self.encrypted { 99 } else { self.method });
        w32(&mut b, dos(e.modified));
        w32(&mut b, if self.encrypted { 0 } else { self.crc });
        w32(&mut b, if large { u32::MAX } else { self.packed as u32 });
        w32(&mut b, if large { u32::MAX } else { e.size as u32 });
        w16(&mut b, name.len().try_into().map_err(|_| bad())?);
        w16(&mut b, extra.len() as u16);
        if central {
            w32(&mut b, 0);
            w16(&mut b, 0);
            w32(&mut b, if e.is_dir { 16 } else { 32 });
            w32(&mut b, self.offset.min(MAX) as u32)
        }
        b.extend(name.as_bytes());
        b.extend(extra);
        Ok(b)
    }
}
pub(super) fn end(count: u64, len: u64, offset: u64, comment: &[u8]) -> Vec<u8> {
    let mut b = vec![];
    if count >= 65535 || len >= MAX || offset >= MAX {
        w32(&mut b, 0x06064b50);
        w64(&mut b, 44);
        w16(&mut b, 45);
        w16(&mut b, 45);
        w64(&mut b, 0);
        w64(&mut b, count);
        w64(&mut b, count);
        w64(&mut b, len);
        w64(&mut b, offset);
        w32(&mut b, 0x07064b50);
        w32(&mut b, 0);
        w64(&mut b, offset + len);
        w32(&mut b, 1)
    }
    w32(&mut b, 0x06054b50);
    w32(&mut b, 0);
    for _ in 0..2 {
        w16(&mut b, count.min(65535) as u16)
    }
    w32(&mut b, len.min(MAX) as u32);
    w32(&mut b, offset.min(MAX) as u32);
    w16(&mut b, comment.len() as u16);
    b.extend(comment);
    b
}
/// Gives everything a name that isn't taken yet, or takes the place of what has it.
fn resolve(input: Vec<Source>, records: &mut Vec<Record>, conflict: Conflict) -> Vec<Source> {
    // For each name the number of the new file that has it, or nothing if that was there before.
    let mut names: HashMap<String, Option<usize>> = records.iter().map(|r| (key(&r.entry.path), None)).collect();
    let mut gone = HashSet::new();
    let mut result: Vec<Option<Source>> = vec![];
    for mut s in input {
        let mut name = key(&s.entry.path);
        if let Some(&before) = names.get(&name) {
            if s.entry.is_dir {
                continue;
            }
            match conflict {
                Conflict::Skip => continue,
                Conflict::Replace => match before {
                    Some(i) => result[i] = None,
                    None => {
                        gone.insert(name.clone());
                    }
                },
                Conflict::KeepBoth => {
                    s.entry.path = numbered(&s.entry.path, |p| names.contains_key(&key(p)));
                    name = key(&s.entry.path)
                }
            }
        }
        names.insert(name, Some(result.len()));
        result.push(Some(s))
    }
    if !gone.is_empty() {
        records.retain(|r| !gone.contains(&key(&r.entry.path)))
    }
    result.into_iter().flatten().collect()
}
/// What is new of these. Only the folder is named for something in a new one.
fn fresh(records: &[Record], input: &[Source]) -> Vec<String> {
    fn tops(path: &str) -> impl Iterator<Item = &str> {
        path.match_indices('/').map(|m| m.0).chain([path.len()]).map(move |i| &path[..i])
    }
    let there: HashSet<String> = records.iter().flat_map(|r| tops(&r.entry.path)).map(key).collect();
    let mut seen = HashSet::new();
    let new = |s: &Source| tops(&s.entry.path).find(|t| !there.contains(&key(t))).map(str::to_owned);
    input.iter().filter_map(new).filter(|t| seen.insert(t.clone())).collect()
}
/// Writes a new ZIP file, or one that has more in it than an `existing` one. Says what is new.
pub fn write(
    dest: &Path,
    input: Vec<Source>,
    level: Level,
    password: Option<&str>,
    existing: Option<(&Path, Conflict)>,
    ctl: &Control,
) -> Result<(Vec<String>, Vec<PathBuf>)> {
    let mut out = BufWriter::with_capacity(1 << 17, File::create_new(dest)?);
    let mut records = vec![];
    let mut conflict = Conflict::KeepBoth;
    let mut old = None;
    let mut comment = vec![];
    if let Some((path, mode)) = existing {
        conflict = mode;
        let mut file = File::open(path)?;
        let d = directory(&mut file)?;
        records = read(&mut file, ctl)?;
        if records.iter().any(|v| v.entry.encrypted) {
            return Err(Error::Unreadable("This ZIP file has a password. Nothing can be added to it.".into()));
        }
        if d.shift != 0 {
            return Err(Error::Unreadable("There is a program in front of this ZIP file. Nothing can be added to it.".into()));
        }
        file.rewind()?;
        old = Some((file.take(d.start), d.start));
        comment = d.comment
    }
    let input = resolve(input, &mut records, conflict);
    let new = fresh(&records, &input);
    let total = input.iter().map(|s| s.entry.size).chain(old.as_ref().map(|o| o.1)).try_fold(0u64, |n, s| n.checked_add(s)).ok_or(Error::DiskFull)?;
    let meter = Meter { ctl, done: AtomicU64::new(0), total };
    if let Some((mut old, _)) = old {
        let mut b = vec![0; 1 << 20];
        loop {
            let n = old.read(&mut b)?;
            if n == 0 {
                break;
            }
            out.write_all(&b[..n])?;
            meter.step(n as u64, "")?
        }
    }
    let mut count = records.len() as u64;
    let mut central: Vec<u8> = records.into_iter().flat_map(|v| v.raw).collect();
    // One job and one result slot per worker. Refill in order so a slow
    // block cannot cause later results to accumulate without bound.
    thread::scope(|scope| -> Result<()> {
        let mut pool = vec![];
        let jobs = input.iter().enumerate().flat_map(|(i, s)| {
            (0..s.entry.size.div_ceil(BLOCK).max(1)).map(move |j| (i, j * BLOCK))
        });
        let mut jobs = jobs.peekable();
        let list = &input;
        for _ in 0..workers() {
            let Some(job) = jobs.next() else { break };
            let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, u64)>(1);
            let (ret, recv) = std::sync::mpsc::sync_channel(1);
            scope.spawn(move || {
                blocks::in_the_back();
                while let Ok((index, offset)) = rx.recv() {
                    if ret.send(compress(&list[index], offset, level)).is_err() {
                        break;
                    }
                }
            });
            tx.send(job).map_err(|_| bad())?;
            pool.push((tx, recv))
        }
        let mut next = 0;
        for s in &input {
            ctl.check()?;
            let e = &s.entry;
            let pass = password.filter(|_| !e.is_dir);
            let mut header = Header {
                entry: e,
                method: method(e, level),
                encrypted: pass.is_some(),
                offset: out.stream_position()?,
                crc: 0,
                packed: 0,
            };
            let local = header.bytes(false)?;
            out.write_all(&local)?;
            let mut cipher = pass.map(|p| Aes::new(&mut out, p)).transpose()?;
            let mut crc = Crc::new();
            loop {
                ctl.check()?;
                let (tx, rx) = &pool[next % pool.len()];
                next += 1;
                let mut block = rx.recv().map_err(|_| bad())??;
                if let Some(job) = jobs.next() {
                    tx.send(job).map_err(|_| bad())?
                }
                header.method = block.method;
                if let Some(key) = &mut cipher {
                    key.crypt(&mut block.bytes, true)?
                }
                out.write_all(&block.bytes)?;
                crc.combine(&block.crc);
                meter.step(block.crc.amount() as u64, &e.path)?;
                if block.last {
                    break;
                }
            }
            if let Some(key) = cipher {
                out.write_all(&key.finish()?)?
            }
            let end = out.stream_position()?;
            header.packed = end - header.offset - local.len() as u64;
            header.crc = crc.sum();
            out.seek(SeekFrom::Start(header.offset))?;
            out.write_all(&header.bytes(false)?)?;
            out.seek(SeekFrom::Start(end))?;
            central.extend(header.bytes(true)?);
            count += 1;
        }
        Ok(())
    })?;
    let offset = out.stream_position()?;
    out.write_all(&central)?;
    out.write_all(&end(count, central.len() as u64, offset, &comment))?;
    out.flush()?;
    out.get_ref().sync_all()?;
    let changed = not_the_same(&input, ctl)?;
    Ok((new, changed))
}
/// Copies an archive without what `fate` has no name for, and with other names for the rest where
/// it has some. Everything stays packed, and encrypted if it is.
pub fn change(from: &Path, dest: &Path, fate: &dyn Fn(&str) -> Option<String>, ctl: &Control) -> Result<()> {
    let mut file = File::open(from)?;
    let d = directory(&mut file)?;
    if d.shift != 0 {
        return Err(Error::Unreadable("There is a program in front of this ZIP file. It can\u{2019}t be changed.".into()));
    }
    let mut records = read(&mut file, ctl)?;
    let names: Vec<Option<String>> = records.iter().map(|r| fate(&r.entry.path)).collect();
    // Two things must not end up with one name. A folder doesn't have to be in the list itself, so
    // this looks at every part of every path.
    let mut origins: HashMap<String, String> = HashMap::new();
    let mut exact = HashMap::new();
    for (r, new) in records.iter().zip(&names) {
        let Some(new) = new else { continue };
        let old: Vec<&str> = r.entry.path.split('/').collect();
        let mut at = 0;
        for (i, part) in new.split('/').enumerate() {
            at += part.len();
            let original = old[..old.len().min(i + 1)].join("/");
            let was = key(&original);
            let there = origins.entry(key(&new[..at])).or_insert_with(|| was.clone());
            // A ZIP from another system can already have both "A" and "a".
            if *there != was || exact.insert(&new[..at], original.clone()).is_some_and(|old| old != original) {
                return Err(Error::Io("There is something else with that name already.".into()));
            }
            at += 1
        }
    }
    // What belongs to an entry ends where the next one starts.
    let mut order: Vec<usize> = (0..records.len()).collect();
    order.sort_by_key(|i| records[*i].offset);
    let ends: Vec<u64> = order.iter().skip(1).map(|i| records[*i].offset).chain([d.start]).collect();
    if order.iter().zip(&ends).any(|(i, end)| records[*i].offset.checked_add(30).is_none_or(|at| at > *end)) {
        return Err(bad());
    }
    let mut out = BufWriter::with_capacity(1 << 17, File::create_new(dest)?);
    let meter = Meter { ctl, done: AtomicU64::new(0), total: d.start };
    let mut buf = vec![0; 1 << 20];
    let mut copy = |out: &mut BufWriter<File>, from: u64, to: u64| -> Result<()> {
        file.seek(SeekFrom::Start(from))?;
        let mut left = to - from;
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..n])?;
            out.write_all(&buf[..n])?;
            left -= n as u64;
            meter.step(n as u64, "")?
        }
        Ok(())
    };
    // Whatever is in front of the first one stays there. After that, neighbours go in one piece.
    let mut piece = (0, order.first().map_or(d.start, |i| records[*i].offset));
    let mut start = 0;
    let mut local = File::open(from)?;
    for (i, end) in order.iter().zip(ends) {
        let r = &mut records[*i];
        let Some(name) = &names[*i] else {
            copy(&mut out, piece.0, piece.1)?;
            start += piece.1 - piece.0;
            piece = (end, end);
            continue;
        };
        let at = r.offset;
        let new = start + (at - piece.0);
        if *name != r.entry.path {
            let mut head = [0; 30];
            local.seek(SeekFrom::Start(at))?;
            local.read_exact(&mut head)?;
            let rest = at + 30 + u16at(&head, 26)? as u64;
            if !head.starts_with(b"PK\x03\x04") || rest > end {
                return Err(bad());
            }
            let name = if r.entry.is_dir { format!("{name}/") } else { name.clone() };
            let len: u16 = name.len().try_into().map_err(|_| Error::Io("This name is too long.".into()))?;
            copy(&mut out, piece.0, at)?;
            head[26..28].copy_from_slice(&len.to_le_bytes());
            if !name.is_ascii() {
                head[7] |= 8;
                r.raw[9] |= 8
            }
            out.write_all(&head)?;
            out.write_all(name.as_bytes())?;
            let old = u16at(&r.raw, 28)? as usize;
            r.raw.splice(46..46 + old, name.bytes());
            r.raw[28..30].copy_from_slice(&len.to_le_bytes());
            start = new + 30 + len as u64;
            piece.0 = rest
        }
        piece.1 = end;
        r.offset = new
    }
    copy(&mut out, piece.0, piece.1)?;
    let offset = out.stream_position()?;
    let (mut count, mut len) = (0, 0);
    for r in records.iter_mut().zip(&names).filter(|v| v.1.is_some()).map(|v| v.0) {
        ctl.check()?;
        let old = u32at(&r.raw, 42)? as u64;
        if old == MAX {
            // It is in an extra field then, after the sizes if those are there too.
            let mut at = 46 + u16at(&r.raw, 28)? as usize;
            let stop = at + u16at(&r.raw, 30)? as usize;
            while at + 4 <= stop && u16at(&r.raw, at)? != 1 {
                at += 4 + u16at(&r.raw, at + 2)? as usize
            }
            let sizes = [20, 24].into_iter().filter(|p| u32at(&r.raw, *p).is_ok_and(|v| v == u32::MAX)).count();
            let at = at + 4 + 8 * sizes;
            r.raw.get_mut(at..at + 8).filter(|_| at + 8 <= stop).ok_or_else(bad)?.copy_from_slice(&r.offset.to_le_bytes())
        } else if r.offset >= MAX {
            return Err(Error::Unreadable("This ZIP file is too large to be changed.".into()));
        } else {
            r.raw[42..46].copy_from_slice(&(r.offset as u32).to_le_bytes())
        }
        out.write_all(&r.raw)?;
        len += r.raw.len() as u64;
        count += 1
    }
    out.write_all(&end(count, len, offset, &d.comment))?;
    out.flush()?;
    out.get_ref().sync_all()?;
    Ok(())
}
/// The way an entry is listed when it is far behind in a large archive.
#[cfg(test)]
pub fn placed_far(r: &Record) -> Vec<u8> {
    let mut raw = r.raw.clone();
    raw[42..46].fill(0xff);
    let at = 46 + u16at(&raw, 28).unwrap() as usize;
    let mut extra = vec![1, 0, 8, 0];
    extra.extend(r.offset.to_le_bytes());
    let len = u16at(&raw, 30).unwrap() + extra.len() as u16;
    raw[30..32].copy_from_slice(&len.to_le_bytes());
    raw.splice(at..at, extra);
    raw
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn times() {
        // Whatever the time zone is, what was written comes out again.
        for t in [1_735_689_600i64, 1_751_371_200, 1_111_111_112, 4_000_000_000] {
            assert_eq!(unix(dos(t)), t, "{t}");
        }
        assert_eq!([dos(0), dos(-5), dos(200_000_000), dos(i64::MAX)], [NO_DATE; 4]);
        assert_eq!([unix(NO_DATE), unix(0), unix(u32::MAX)], [0; 3]);
        // 15 July 2021, 12:30:40.
        let d = (2021 - 1980) << 25 | 7 << 21 | 15 << 16 | 12 << 11 | 30 << 5 | 20;
        assert!((unix(d) - 1_626_352_240).abs() <= 14 * 3600);
        assert_eq!(dos(unix(d)), d);
        assert_eq!(ticks(133_801_632_000_000_000), 1_735_689_600);
    }
    #[test]
    fn names() {
        assert_eq!(name("Größe".as_bytes(), false), "Größe");
        assert_eq!(name("Größe".as_bytes(), true), "Größe");
        // One byte for each letter, so it can't be UTF-8. What it is depends on the PC.
        assert_eq!(name(b"Gr\x94\xe1e", false).chars().count(), 5);
        assert_eq!(name(b"a\xff", true), "a\u{fffd}");
    }
    #[test]
    fn zip64() {
        let e = Entry {
            path: "a".into(),
            size: MAX + 1,
            ..Default::default()
        };
        let h = Header {
            entry: &e,
            method: 8,
            encrypted: false,
            offset: MAX + 42,
            packed: MAX + 2,
            crc: 0,
        }
        .bytes(true)
        .unwrap();
        assert_eq!(u32at(&h, 42).unwrap(), u32::MAX);
        assert_eq!(u64at(&h, 51).unwrap(), MAX + 1);
        assert_eq!(u64at(&h, 67).unwrap(), MAX + 42);
        let tail = end(65536, 0, 0, b"");
        assert_eq!(u64at(&tail, 32).unwrap(), 65536);
        assert_eq!(u32at(&tail, 56).unwrap(), 0x07064b50)
    }
}
