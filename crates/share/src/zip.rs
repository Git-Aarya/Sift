//! Single pass, stored ZIP. Keep only the central directory, with a hard memory limit.
use super::http::{self, Progress};
use std::{
    collections::HashSet,
    fs,
    io::{self, BufWriter, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};
use windows::Win32::{
    Foundation::FILETIME, Storage::FileSystem::FileTimeToLocalFileTime,
    System::WindowsProgramming::FileTimeToDosDateTime,
};

const MAX: u64 = u32::MAX as u64;
const DIRECTORY_LIMIT: usize = 16 * 1024 * 1024;
const FLAGS: u16 = 0x0808; // UTF-8, CRC follows the data.

fn words(out: &mut Vec<u8>, values: &[u16]) {
    for n in values {
        out.extend(n.to_le_bytes())
    }
}
fn longs(out: &mut Vec<u8>, values: &[u32]) {
    for n in values {
        out.extend(n.to_le_bytes())
    }
}
fn sizes(len: u64, offset: u64) -> Vec<u8> {
    let mut v = Vec::new();
    if len >= MAX || offset >= MAX {
        words(&mut v, &[1, 0]);
        if len >= MAX {
            v.extend(len.to_le_bytes());
            v.extend(len.to_le_bytes())
        }
        if offset >= MAX {
            v.extend(offset.to_le_bytes())
        }
        v[2] = (v.len() - 4) as u8;
    }
    v
}

/// Local time and date, the way ZIP files write them. 1980 when there is none.
fn dos(modified: u64) -> [u16; 2] {
    let t = FILETIME {
        dwLowDateTime: modified as u32,
        dwHighDateTime: (modified >> 32) as u32,
    };
    let (mut local, mut date, mut time) = (FILETIME::default(), 0, 0);
    unsafe {
        if FileTimeToLocalFileTime(&t, &mut local).is_err()
            || FileTimeToDosDateTime(&local, &mut date, &mut time).is_err()
        {
            return [0, 33];
        }
    }
    [time, date]
}

struct Stream<W> {
    out: W,
    pos: u64,
    central: Vec<u8>,
    count: u64,
}

struct Checked<'a, W> {
    stream: &'a mut Stream<W>,
    crc: flate2::Crc,
}
impl<W: Write> Write for Checked<'_, W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.stream.emit(data)?;
        self.crc.update(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.out.flush()
    }
}
impl<W: Write> Stream<W> {
    fn emit(&mut self, data: &[u8]) -> io::Result<()> {
        self.out.write_all(data)?;
        self.pos += data.len() as u64;
        Ok(())
    }
    fn add(
        &mut self,
        path: &Path,
        mut name: String,
        depth: u32,
        progress: &mut Progress<'_>,
    ) -> io::Result<()> {
        progress.check()?;
        if depth > 128
            || name.len() >= 65535
            || self.central.len() + name.len() + 80 > DIRECTORY_LIMIT
        {
            return Err(io::Error::other("Too many files or folders in this ZIP."));
        }
        let file = match http::open(path) {
            Ok(f) => f,
            Err(e) if depth > 0 => {
                progress.skipped(&name, &e);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        let dir = meta.is_dir();
        if dir {
            name.push('/')
        }
        let len = if dir { 0 } else { meta.len() };
        let size = len.min(MAX) as u32;
        let offset = self.pos;
        let version = if len >= MAX || offset >= MAX { 45 } else { 20 };
        let extra = sizes(len, 0);
        let [time, date] = dos(meta.last_write_time());
        let common = [version, FLAGS, 0, time, date];
        let mut buf = Vec::new();
        longs(&mut buf, &[0x04034b50]);
        words(&mut buf, &common);
        longs(&mut buf, &[0, size, size]);
        words(&mut buf, &[name.len() as u16, extra.len() as u16]);
        self.emit(&buf)?;
        self.emit(name.as_bytes())?;
        self.emit(&extra)?;
        let mut checked = Checked {
            stream: self,
            crc: flate2::Crc::new(),
        };
        progress.copy(&file, &mut checked, len)?;
        let crc = checked.crc.sum();
        buf.clear();
        longs(&mut buf, &[0x08074b50, crc]);
        if len >= MAX {
            buf.extend(len.to_le_bytes());
            buf.extend(len.to_le_bytes())
        } else {
            longs(&mut buf, &[size, size])
        }
        self.emit(&buf)?;
        let extra = sizes(len, offset);
        let c = &mut self.central;
        longs(c, &[0x02014b50]);
        words(c, &[45]);
        words(c, &common);
        longs(c, &[crc, size, size]);
        words(c, &[name.len() as u16, extra.len() as u16, 0, 0, 0]);
        longs(c, &[if dir { 16 } else { 0 }, offset.min(MAX) as u32]);
        c.extend(name.as_bytes());
        c.extend(extra);
        self.count += 1;
        if dir {
            for item in fs::read_dir(path)? {
                progress.check()?;
                let item = item?;
                let leaf = item.file_name().to_string_lossy().into_owned();
                if item.file_type()?.is_symlink()
                    || !http::safe(&leaf)
                    || leaf.starts_with(".sift-") && leaf.ends_with(".part")
                {
                    continue;
                }
                self.add(&item.path(), format!("{name}{leaf}"), depth + 1, progress)?;
            }
        }
        Ok(())
    }
    fn finish(mut self) -> io::Result<()> {
        let start = self.pos;
        let len = self.central.len() as u64;
        self.out.write_all(&self.central)?;
        let mut end = Vec::new();
        if self.count >= 65535 || start >= MAX {
            longs(&mut end, &[0x06064b50, 44, 0]);
            words(&mut end, &[45, 45]);
            longs(&mut end, &[0, 0]);
            for value in [self.count, self.count, len, start] {
                end.extend(value.to_le_bytes())
            }
            longs(&mut end, &[0x07064b50, 0]);
            end.extend((start + len).to_le_bytes());
            longs(&mut end, &[1]);
        }
        let count = self.count.min(65535) as u16;
        longs(&mut end, &[0x06054b50]);
        words(&mut end, &[0, 0, count, count]);
        longs(&mut end, &[len as u32, start.min(MAX) as u32]);
        words(&mut end, &[0]);
        self.out.write_all(&end)?;
        self.out.flush()
    }
}

pub fn send(out: impl Write, paths: &[PathBuf], progress: &mut Progress<'_>) -> io::Result<()> {
    let mut zip = Stream {
        out: BufWriter::with_capacity(65536, out),
        central: Vec::new(),
        pos: 0,
        count: 0,
    };
    let mut used = HashSet::new();
    for p in paths {
        let name = http::filename(p);
        let name = if name.is_empty() { "Folder" } else { &name };
        if !http::safe(name) {
            return Err(io::Error::other("This name cannot be used inside a ZIP."));
        }
        let dir = p.is_dir();
        for n in 1.. {
            let candidate = http::unique(name, n, dir);
            if used.insert(candidate.to_uppercase()) {
                zip.add(p, candidate, 0, progress)?;
                break;
            }
        }
    }
    zip.finish()
}
