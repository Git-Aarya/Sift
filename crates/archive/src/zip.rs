use super::*;
use crypto::{Aes, Legacy};
use flate2::{Compression, Crc};
use std::io::{BufReader, BufWriter};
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
pub(super) fn name(data: &[u8], utf8: bool) -> Result<String> {
    if utf8 {
        return String::from_utf8(data.into()).map_err(|_| bad());
    }
    use windows::Win32::Globalization::*;
    let mut out = vec![0; data.len()];
    let n = unsafe { MultiByteToWideChar(0, MB_ERR_INVALID_CHARS, data, Some(&mut out)) };
    if n <= 0 {
        return Err(bad());
    }
    String::from_utf16(&out[..n as usize]).map_err(|_| bad())
}
fn dos(ts: i64) -> u32 {
    let mut days = ts.div_euclid(86400) - 3652;
    let mut year = 1980;
    if days < 0 {
        return 0x00210000;
    }
    while year < 2107 {
        let n = if year % 4 == 0 && year != 2100 {
            366
        } else {
            365
        };
        if days < n {
            break;
        }
        year += 1;
        days -= n
    }
    let mut month = 1;
    for count in [
        31,
        if year % 4 == 0 && year != 2100 {
            29
        } else {
            28
        },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
    ] {
        if days < count {
            break;
        }
        days -= count;
        month += 1
    }
    let sec = ts.rem_euclid(86400) as u32;
    ((year - 1980) << 25)
        | (month << 21)
        | ((days.min(30) as u32 + 1) << 16)
        | ((sec / 3600) << 11)
        | ((sec / 60 % 60) << 5)
        | (sec % 60 / 2)
}
fn unix(d: u32) -> i64 {
    let year = (d >> 25) as i64 + 1980;
    let month = ((d >> 21) & 15) as i64;
    let day = ((d >> 16) & 31) as i64;
    if !(1..=12).contains(&month) || day == 0 {
        return 0;
    }
    let y = year - i64::from(month <= 2);
    let days =
        365 * y + y / 4 - y / 100 + y / 400 + (153 * ((month + 9) % 12) + 2) / 5 + day - 719469;
    days * 86400
        + ((d >> 11) & 31) as i64 * 3600
        + ((d >> 5) & 63) as i64 * 60
        + (d & 31) as i64 * 2
}
pub struct Record {
    pub entry: Entry,
    flags: u16,
    method: u16,
    offset: u64,
    crc: u32,
    stamp: u32,
    aes: Option<(u16, usize)>,
    raw: Vec<u8>,
    central: u64,
}
impl Record {
    pub fn supported(&self) -> bool {
        matches!(self.method, 0 | 8) && self.flags & 0x40 == 0
    }
}
fn directory(f: &mut File) -> Result<(u64, u64, u64)> {
    let size = f.metadata()?.len();
    let n = size.min(65557);
    f.seek(SeekFrom::Start(size - n))?;
    let mut tail = vec![0; n as usize];
    f.read_exact(&mut tail)?;
    let pos = tail
        .windows(4)
        .enumerate()
        .rev()
        .find_map(|(i, b)| {
            (b == b"PK\x05\x06" && i + 22 + u16at(&tail, i + 20).ok()? as usize == tail.len())
                .then_some(i)
        })
        .ok_or_else(bad)?;
    let end = &tail[pos..];
    if u32at(end, 4)? != 0 || u16at(end, 8)? != u16at(end, 10)? {
        return Err(bad());
    }
    let count = u16at(end, 10)? as u64;
    let len = u32at(end, 12)? as u64;
    let offset = u32at(end, 16)? as u64;
    let start = size - n + pos as u64;
    if start >= 20 {
        f.seek(SeekFrom::Start(start - 20))?;
        let mut loc = [0; 20];
        f.read_exact(&mut loc)?;
        if loc.starts_with(b"PK\x06\x07") {
            let at = u64at(&loc, 8)?;
            f.seek(SeekFrom::Start(at))?;
            let mut h = [0; 56];
            f.read_exact(&mut h)?;
            if !h.starts_with(b"PK\x06\x06")
                || u64at(&h, 16)? != 0
                || u64at(&h, 24)? != u64at(&h, 32)?
            {
                return Err(bad());
            }
            return Ok((u64at(&h, 32)?, u64at(&h, 40)?, u64at(&h, 48)?));
        }
    }
    Ok((count, len, offset))
}
pub fn read(mut f: File, ctl: &Control) -> Result<Vec<Record>> {
    let (count, len, central) = directory(&mut f)?;
    if count > 1_000_000
        || len > 256 << 20
        || count > len / 46
        || central.checked_add(len).ok_or_else(bad)? > f.metadata()?.len()
    {
        return Err(bad());
    }
    f.seek(SeekFrom::Start(central))?;
    let mut r = BufReader::new(f.take(len));
    let mut records = vec![];
    for _ in 0..count {
        ctl.check()?;
        let mut raw = vec![0; 46];
        r.read_exact(&mut raw)?;
        if !raw.starts_with(b"PK\x01\x02") || u16at(&raw, 34)? != 0 {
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
        let kind = (attr >> 16) & 0xf000;
        if !matches!(kind, 0 | 0x4000 | 0x8000) || attr & 0x400 != 0 {
            return Err(unsafe_path());
        }
        let name = name(&raw[46..46 + name_len], flags & 2048 != 0)?;
        let is_dir = name.ends_with(['/', '\\']) || attr & 16 != 0 || kind == 0x4000;
        let path = clean(&name)?;
        let mut modified = unix(stamp);
        let mut aes = None;
        let mut zip64 = false;
        let mut rest = &raw[46 + name_len..46 + name_len + extra_len];
        while !rest.is_empty() {
            let tag = u16at(rest, 0)?;
            let n = u16at(rest, 2)? as usize;
            let data = rest.get(4..4 + n).ok_or_else(bad)?;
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
                    zip64 = true
                }
                0x5455 if n >= 5 && data[0] & 1 != 0 => modified = u32at(data, 1)? as i64,
                0x9901 => {
                    let version = u16at(data, 0)?;
                    if n != 7
                        || method != 99
                        || !matches!(version, 1 | 2)
                        || &data[2..4] != b"AE"
                        || flags & 1 == 0
                    {
                        return Err(bad());
                    }
                    let salt = match data[4] {
                        1 => 8,
                        2 => 12,
                        3 => 16,
                        _ => return Err(bad()),
                    };
                    aes = Some((version, salt));
                    method = u16at(data, 5)?
                }
                _ => {}
            }
        }
        if !zip64 && [packed, size, offset].contains(&MAX)
            || offset >= central
            || packed > central - offset
            || is_dir && size != 0
        {
            return Err(bad());
        }
        let entry = Entry {
            path,
            is_dir,
            size,
            packed: Some(packed),
            modified,
            encrypted: flags & 1 != 0,
        };
        records.push(Record {
            entry,
            flags,
            offset,
            method,
            stamp,
            crc,
            aes,
            raw,
            central,
        })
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
pub fn extract(
    f: &mut File,
    r: &Record,
    password: Option<&str>,
    w: &mut File,
    meter: &Meter,
) -> Result<()> {
    f.seek(SeekFrom::Start(r.offset))?;
    let mut local = [0; 30];
    f.read_exact(&mut local)?;
    if !local.starts_with(b"PK\x03\x04")
        || u16at(&local, 8)? != u16at(&r.raw, 10)?
        || u16at(&local, 6)? != r.flags
    {
        return Err(bad());
    }
    let n = u16at(&local, 26)? as usize;
    let mut name = vec![0; n];
    f.read_exact(&mut name)?;
    if n != u16at(&r.raw, 28)? as usize || r.raw[46..46 + n] != name {
        return Err(unsafe_path());
    }
    let pos = f.seek(SeekFrom::Current(u16at(&local, 28)? as i64))?;
    let mut left = r.entry.packed.ok_or_else(bad)?;
    if pos.checked_add(left).ok_or_else(bad)? > r.central {
        return Err(bad());
    }
    let cipher = if r.entry.encrypted {
        let pass = password.ok_or(Error::Password { wrong: false })?;
        if let Some((_, len)) = r.aes {
            left = left.checked_sub(len as u64 + 12).ok_or_else(bad)?;
            Cipher::Aes(Aes::open(f, pass, len)?)
        } else {
            left = left.checked_sub(12).ok_or_else(bad)?;
            let check = if r.flags & 8 == 0 {
                r.crc >> 24
            } else {
                r.stamp >> 8
            };
            Cipher::Old(Legacy::open(f, pass, check as u8)?)
        }
    } else {
        Cipher::Plain
    };
    let mut input = Input {
        file: f,
        left,
        cipher,
    };
    let mut crc = Crc::new();
    let mut done = 0u64;
    let mut buf = vec![0; 65536];
    let failure = || {
        if r.entry.encrypted {
            Error::Password { wrong: true }
        } else {
            bad()
        }
    };
    {
        let mut src: Box<dyn Read + '_> = if r.method == 8 {
            Box::new(flate2::read::DeflateDecoder::new(&mut input))
        } else {
            Box::new(&mut input)
        };
        loop {
            meter.ctl.check()?;
            let n = src.read(&mut buf).map_err(|_| failure())?;
            if n == 0 {
                break;
            }
            done = done.checked_add(n as u64).ok_or_else(bad)?;
            if done > r.entry.size {
                return Err(unsafe_path());
            }
            w.write_all(&buf[..n])?;
            crc.update(&buf[..n]);
            meter.step(n as u64, &r.entry.path)?;
        }
    }
    if input.left != 0 || done != r.entry.size {
        return Err(failure());
    }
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
    if e.is_dir
        || level == Level::Store
        || e.size == 0
        || e.path.rsplit('.').next().is_some_and(|v| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                "jpg"
                    | "jpeg"
                    | "png"
                    | "webp"
                    | "gif"
                    | "avif"
                    | "heic"
                    | "mp3"
                    | "mp4"
                    | "mkv"
                    | "mov"
                    | "ogg"
                    | "zip"
                    | "7z"
                    | "rar"
                    | "gz"
                    | "xz"
                    | "zst"
                    | "docx"
                    | "pptx"
                    | "xlsx"
            )
        })
    {
        0
    } else {
        8
    }
}
struct Block {
    bytes: Vec<u8>,
    crc: Crc,
    last: bool,
}
fn compress(s: &Source, offset: u64, level: Level) -> Result<Block> {
    let n = (s.entry.size - offset).min(BLOCK) as usize;
    let last = offset + n as u64 == s.entry.size;
    let mut bytes = vec![0; n];
    if !s.entry.is_dir {
        let mut f = File::open(&s.path)?;
        if f.metadata()?.len() != s.entry.size {
            return Err(bad());
        }
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(&mut bytes)?
    }
    let mut crc = Crc::new();
    crc.update(&bytes);
    if method(&s.entry, level) == 8 {
        let mode = match level {
            Level::Fast => Compression::fast(),
            Level::Smallest => Compression::best(),
            _ => Compression::default(),
        };
        let mut stream = flate2::write::DeflateEncoder::new(Vec::with_capacity(n / 2), mode);
        stream.write_all(&bytes)?;
        // A sync flush ends on a byte boundary without setting BFINAL.
        // Only the last independent encoder writes a final block.
        if last {
            bytes = stream.finish()?
        } else {
            stream.flush()?;
            bytes = std::mem::take(stream.get_mut())
        }
    }
    Ok(Block { bytes, crc, last })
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
fn end(count: u64, len: u64, offset: u64) -> Vec<u8> {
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
    w16(&mut b, 0);
    b
}
fn resolve(input: Vec<Source>, records: &mut Vec<Record>, conflict: Conflict) -> Vec<Source> {
    let mut names: HashSet<_> = records
        .iter()
        .map(|r| r.entry.path.to_lowercase())
        .collect();
    let mut result = vec![];
    for mut s in input {
        let key = s.entry.path.to_lowercase();
        if !names.insert(key.clone()) {
            if s.entry.is_dir {
                continue;
            }
            match conflict {
                Conflict::Skip => continue,
                Conflict::Replace => {
                    records.retain(|v| v.entry.path.to_lowercase() != key);
                    result.retain(|v: &Source| v.entry.path.to_lowercase() != key)
                }
                Conflict::KeepBoth => {
                    let original = PathBuf::from(&s.entry.path);
                    let stem = original.file_stem().unwrap_or_default().to_string_lossy();
                    let ext = original
                        .extension()
                        .map_or(String::new(), |e| format!(".{}", e.to_string_lossy()));
                    for n in 2u64.. {
                        let proposed = original
                            .with_file_name(format!("{stem} ({n}){ext}"))
                            .to_string_lossy()
                            .replace('\\', "/");
                        if names.insert(proposed.to_lowercase()) {
                            s.entry.path = proposed;
                            break;
                        }
                    }
                }
            }
        }
        result.push(s)
    }
    result
}
pub fn write(
    dest: &Path,
    input: Vec<Source>,
    level: Level,
    password: Option<&str>,
    existing: Option<(&Path, Conflict)>,
    ctl: &Control,
) -> Result<()> {
    let mut out = BufWriter::new(File::create_new(dest)?);
    let mut records = vec![];
    let mut conflict = Conflict::KeepBoth;
    if let Some((path, mode)) = existing {
        conflict = mode;
        let mut file = File::open(path)?;
        let (_, _, offset) = directory(&mut file)?;
        records = read(file.try_clone()?, ctl)?;
        if records.iter().any(|v| v.entry.encrypted) {
            return Err(Error::Unreadable(
                "Adding unprotected files to an encrypted ZIP is not supported.".into(),
            ));
        }
        file.rewind()?;
        let mut part = file.take(offset);
        let mut b = vec![0; 65536];
        loop {
            ctl.check()?;
            let n = part.read(&mut b)?;
            if n == 0 {
                break;
            }
            out.write_all(&b[..n])?
        }
    }
    let input = resolve(input, &mut records, conflict);
    let mut count = records.len() as u64;
    let mut central: Vec<u8> = records.into_iter().flat_map(|v| v.raw).collect();
    let total = input.iter().try_fold(0u64, |n, s| {
        n.checked_add(s.entry.size).ok_or(Error::DiskFull)
    })?;
    let meter = Meter {
        ctl,
        done: AtomicU64::new(0),
        total,
    };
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
    out.write_all(&end(count, central.len() as u64, offset))?;
    out.flush()?;
    out.get_ref().sync_all()?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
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
        let tail = end(65536, 0, 0);
        assert_eq!(u64at(&tail, 32).unwrap(), 65536);
        assert_eq!(u32at(&tail, 56).unwrap(), 0x07064b50)
    }
}
