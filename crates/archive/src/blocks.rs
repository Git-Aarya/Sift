//! Compressing a long stream in blocks, by several threads at once. Each block can be unpacked
//! without the ones before it, which costs a little size and saves most of the time.

use super::*;
use flate2::{Compress, Compression, Crc, FlushCompress, Status};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

/// Threads that each work on one block. The results come back in the order of the blocks.
pub struct Crew<R> {
    hands: Vec<(SyncSender<Vec<u8>>, Receiver<Result<R>>)>,
    most: usize,
    work: Arc<dyn Fn(Vec<u8>) -> Result<R> + Send + Sync>,
    given: usize,
    taken: usize,
}
impl<R: Send + 'static> Crew<R> {
    pub fn new(most: usize, work: impl Fn(Vec<u8>) -> Result<R> + Send + Sync + 'static) -> Self {
        Crew { hands: vec![], most: most.max(1), work: Arc::new(work), given: 0, taken: 0 }
    }
    /// Hands over the next block. When everybody is busy, this waits for the oldest result.
    pub fn give(&mut self, block: Vec<u8>) -> Result<Option<R>> {
        let done = if self.given - self.taken == self.most { self.take()? } else { None };
        let i = self.given % self.most;
        if self.hands.len() == i {
            // Nobody waits for them when something goes wrong. They end after the block they are at.
            let (tx, blocks) = sync_channel::<Vec<u8>>(1);
            let (results, rx) = sync_channel(1);
            let work = self.work.clone();
            thread::spawn(move || {
                in_the_back();
                blocks.into_iter().try_for_each(|b| results.send(work(b)))
            });
            self.hands.push((tx, rx))
        }
        self.hands[i].0.send(block).map_err(|_| bad())?;
        self.given += 1;
        Ok(done)
    }
    /// The oldest result, or nothing when all of them have been taken.
    pub fn take(&mut self) -> Result<Option<R>> {
        if self.taken == self.given {
            return Ok(None);
        }
        let r = self.hands[self.taken % self.most].1.recv().map_err(|_| bad())??;
        self.taken += 1;
        Ok(Some(r))
    }
}

/// Whatever someone does in the meantime is more important than what this thread works on.
pub fn in_the_back() {
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

/// A piece of a Deflate stream. If it isn't the last one, it ends on a whole byte, so that the
/// next one can simply follow.
pub fn deflate(data: &[u8], level: Level, last: bool) -> Vec<u8> {
    let level = Compression::new([0, 2, 6, 9][level as usize]);
    let mut z = Compress::new(level, false);
    let mut out = Vec::with_capacity(data.len() / 2 + 4096);
    let flush = if last { FlushCompress::Finish } else { FlushCompress::Sync };
    let whole = loop {
        let before = (z.total_in(), z.total_out());
        let status = z.compress_vec(&data[z.total_in() as usize..], &mut out, flush);
        let read = z.total_in() == data.len() as u64;
        match status {
            Ok(Status::StreamEnd) => break read && last,
            Err(_) => break false,
            // It only has everything out when there was room for more.
            Ok(_) if out.len() < out.capacity() => {
                if !last && read {
                    break out.ends_with(&[0, 0, 0xff, 0xff]);
                }
                if before == (z.total_in(), z.total_out()) {
                    break false;
                }
            }
            Ok(_) => {}
        }
        out.reserve(data.len() / 4 + 4096)
    };
    // A library that forgets the end of a block has been seen. Then it goes in as it is.
    if whole { out } else { stored(data, last) }
}
fn stored(data: &[u8], last: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 10000 + 16);
    let mut add = |part: &[u8], end: bool| {
        out.push(end as u8);
        out.extend((part.len() as u16).to_le_bytes());
        out.extend((!(part.len() as u16)).to_le_bytes());
        out.extend(part)
    };
    let count = data.len().div_ceil(65535);
    for (i, part) in data.chunks(65535).enumerate() {
        add(part, last && i + 1 == count)
    }
    if data.is_empty() {
        add(&[], last)
    }
    out
}

/// Takes the bytes of an archive as they are made.
pub trait Sink {
    fn put(&mut self, data: &[u8]) -> Result<()>;
    /// Writes what is left, and returns the file it all went to.
    fn end(self: Box<Self>) -> Result<File>;
}
pub struct Plain(pub io::BufWriter<File>);
impl Sink for Plain {
    fn put(&mut self, data: &[u8]) -> Result<()> {
        Ok(self.0.write_all(data)?)
    }
    fn end(self: Box<Self>) -> Result<File> {
        self.0.into_inner().map_err(|e| e.into_error().into())
    }
}

/// GZIP. One stream, like any other program writes it.
pub struct Gz {
    out: File,
    block: Vec<u8>,
    crew: Crew<(Vec<u8>, Crc)>,
    crc: Crc,
}
const GZ_BLOCK: usize = 1 << 20;
impl Gz {
    pub fn new(mut out: File, level: Level) -> Result<Gz> {
        out.write_all(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255])?;
        let crew = Crew::new(workers(), move |b: Vec<u8>| {
            let mut crc = Crc::new();
            crc.update(&b);
            Ok((deflate(&b, level, false), crc))
        });
        Ok(Gz { out, block: Vec::with_capacity(GZ_BLOCK), crew, crc: Crc::new() })
    }
    fn write(&mut self, done: Option<(Vec<u8>, Crc)>) -> Result<bool> {
        let Some((bytes, crc)) = done else { return Ok(false) };
        self.crc.combine(&crc);
        self.out.write_all(&bytes)?;
        Ok(true)
    }
}
impl Sink for Gz {
    fn put(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let n = data.len().min(GZ_BLOCK - self.block.len());
            self.block.extend(&data[..n]);
            data = &data[n..];
            if self.block.len() == GZ_BLOCK {
                let done = self.crew.give(std::mem::replace(&mut self.block, Vec::with_capacity(GZ_BLOCK)))?;
                self.write(done)?;
            }
        }
        Ok(())
    }
    fn end(mut self: Box<Self>) -> Result<File> {
        let done = self.crew.give(std::mem::take(&mut self.block))?;
        self.write(done)?;
        while let Some(done) = self.crew.take()? {
            self.write(Some(done))?;
        }
        // An empty last block, then what it all adds up to.
        self.out.write_all(&[3, 0])?;
        self.out.write_all(&self.crc.sum().to_le_bytes())?;
        self.out.write_all(&self.crc.amount().to_le_bytes())?;
        Ok(self.out)
    }
}

/// How LZMA is used for a level: what the library calls it, and how much goes into a block.
#[derive(Clone, Copy)]
pub struct Lzma {
    pub preset: u32,
    pub block: usize,
    pub hands: usize,
}
impl Lzma {
    pub fn new(level: Level, total: u64) -> Lzma {
        let preset = match level {
            Level::Store => 0,
            Level::Fast => 1,
            Level::Normal => 5,
            // It only gets smaller with more memory when there is a lot of it.
            Level::Smallest => match total >> 20 {
                0..=8 => 6,
                ..=64 => 7,
                ..=512 => 8,
                _ => 9,
            },
        };
        // What one thread needs in megabytes, and what it goes back to for something similar.
        let (memory, window) = [(3, 1), (9, 1), (17, 2), (32, 4), (48, 4), (94, 8), (94, 8), (186, 16), (370, 32), (674, 64)][preset as usize];
        let block = (window * 2).max(4) << 20;
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let free = unsafe { GlobalMemoryStatusEx(&mut m) }.map_or(1 << 30, |_| m.ullAvailPhys);
        let hands = (free / 4) as usize / ((memory << 20) + block * 2);
        Lzma { preset, block, hands: hands.clamp(1, workers().min(6)) }
    }
}

/// One block of an XZ file, and where in it what is.
pub struct Xz {
    bytes: Vec<u8>,
    /// Says how much of what came before has to be kept to unpack it.
    pub dictionary: u8,
    data: std::ops::Range<usize>,
    /// How much of it counts, without what fills it up to a round number.
    counts: u64,
    size: u64,
    check: u8,
}
impl Xz {
    pub fn new(data: &[u8], preset: u32) -> Result<Xz> {
        let bytes = system::xz(data, preset)?;
        let wrong = || Error::Io("The archive couldn\u{2019}t be written.".into());
        let ends = bytes.len() >= 32 && bytes.starts_with(b"\xfd7zXZ\0\0") && bytes.ends_with(b"YZ");
        let check = ends.then(|| bytes[7]).filter(|c| *c < 16).ok_or_else(wrong)?;
        let sum = [0, 4, 4, 4, 8, 8, 8, 16, 16, 16, 32, 32, 32, 64, 64, 64][check as usize];
        let end = bytes.len() - 12;
        let index = (u32::from_le_bytes([bytes[end + 4], bytes[end + 5], bytes[end + 6], bytes[end + 7]]) as usize + 1) * 4;
        let index = end.checked_sub(index).filter(|i| *i > 12).ok_or_else(wrong)?;
        let mut at = index + 1;
        let mut number = || {
            let mut v = 0u64;
            for shift in (0..63).step_by(7) {
                let b = *bytes.get(at)?;
                at += 1;
                v |= ((b & 127) as u64) << shift;
                if b < 128 {
                    return Some(v);
                }
            }
            None
        };
        let (count, counts, size) = (number(), number(), number());
        let (Some(1), Some(counts), Some(size)) = (count, counts, size) else { return Err(wrong()) };
        let header = (bytes[12] as usize + 1) * 4;
        let last = (12 + counts as usize).checked_sub(sum).filter(|l| *l > 12 + header && *l < index).ok_or_else(wrong)?;
        // Nothing but one LZMA2 without any sizes, which is all the library ever writes.
        if bytes[13] != 0 || bytes[14..16] != [0x21, 1] || size != data.len() as u64 || bytes[last - 1] != 0 {
            return Err(wrong());
        }
        Ok(Xz { dictionary: bytes[16], data: 12 + header..last - 1, counts, size, check, bytes })
    }
    /// The LZMA2 in it. Another one can follow, because each starts from nothing. At the very end
    /// there has to be a zero.
    pub fn lzma2(&self) -> &[u8] {
        &self.bytes[self.data.clone()]
    }
}
/// An XZ file with all of the blocks in one stream.
pub struct XzFile {
    out: File,
    block: Vec<u8>,
    crew: Crew<Xz>,
    how: Lzma,
    index: Vec<u8>,
    count: u64,
    check: u8,
}
fn number(out: &mut Vec<u8>, mut v: u64) {
    while v > 127 {
        out.push(v as u8 | 128);
        v >>= 7
    }
    out.push(v as u8)
}
pub fn sum(b: &[u8]) -> [u8; 4] {
    let mut c = Crc::new();
    c.update(b);
    c.sum().to_le_bytes()
}
impl XzFile {
    pub fn new(out: File, level: Level, total: u64) -> XzFile {
        let how = Lzma::new(level, total);
        XzFile { out, block: vec![], crew: Crew::new(how.hands, move |b: Vec<u8>| Xz::new(&b, how.preset)), how, index: vec![], count: 0, check: 0 }
    }
    fn write(&mut self, done: Option<Xz>) -> Result<bool> {
        let Some(x) = done else { return Ok(false) };
        if self.count == 0 {
            self.out.write_all(&x.bytes[..12])?;
            self.check = x.check
        }
        self.out.write_all(&x.bytes[12..12 + (x.counts as usize).next_multiple_of(4)])?;
        number(&mut self.index, x.counts);
        number(&mut self.index, x.size);
        self.count += 1;
        Ok(true)
    }
}
impl Sink for XzFile {
    fn put(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let n = data.len().min(self.how.block - self.block.len());
            self.block.extend(&data[..n]);
            data = &data[n..];
            if self.block.len() == self.how.block {
                let done = self.crew.give(std::mem::take(&mut self.block))?;
                self.write(done)?;
            }
        }
        Ok(())
    }
    fn end(mut self: Box<Self>) -> Result<File> {
        if !self.block.is_empty() {
            let done = self.crew.give(std::mem::take(&mut self.block))?;
            self.write(done)?;
        }
        while let Some(done) = self.crew.take()? {
            self.write(Some(done))?;
        }
        let mut index = vec![0];
        number(&mut index, self.count);
        index.append(&mut self.index);
        index.resize(index.len().next_multiple_of(4), 0);
        let end = sum(&index);
        index.extend(end);
        let mut foot = (index.len() as u32 / 4 - 1).to_le_bytes().to_vec();
        foot.extend([0, self.check]);
        self.out.write_all(&index)?;
        self.out.write_all(&sum(&foot))?;
        self.out.write_all(&foot)?;
        self.out.write_all(b"YZ")?;
        Ok(self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inflate(all: &[u8]) -> Vec<u8> {
        let mut out = vec![];
        flate2::read::DeflateDecoder::new(all).read_to_end(&mut out).unwrap();
        out
    }
    #[test]
    fn pieces_follow_each_other() {
        let mut seed = 7u32;
        let data: Vec<u8> = (0..1_500_000u32)
            .map(|i| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                if i % 5000 < 2500 { (seed >> 24) as u8 } else { (i % 90) as u8 }
            })
            .collect();
        for level in [Level::Store, Level::Fast, Level::Normal, Level::Smallest] {
            for size in [1, 7, 65_535, 65_536, 300_000, 1_048_576] {
                let some = &data[..if size < 100 { 500 } else { data.len() }];
                let count = some.len().div_ceil(size);
                let all: Vec<u8> = some.chunks(size).enumerate().flat_map(|(i, b)| deflate(b, level, i + 1 == count)).collect();
                assert!(inflate(&all) == some, "{level:?} {size}");
            }
            assert!(inflate(&deflate(&[], level, true)).is_empty());
        }
        for size in [1, 65_535, 65_536, 1 << 20] {
            let some = &data[..if size < 100 { 500 } else { data.len() }];
            let count = some.len().div_ceil(size);
            let all: Vec<u8> = some.chunks(size).enumerate().flat_map(|(i, b)| stored(b, i + 1 == count)).collect();
            assert!(inflate(&all) == some, "{size}");
        }
        assert!(inflate(&stored(&[], true)).is_empty());
    }
    #[test]
    fn in_order() {
        let mut crew = Crew::new(4, |b: Vec<u8>| {
            thread::sleep(Duration::from_millis(3 * (b[0] % 5) as u64));
            if b[0] == 77 { Err(bad()) } else { Ok(b[0]) }
        });
        let mut got = vec![];
        for i in 0..40 {
            got.extend(crew.give(vec![i]).unwrap())
        }
        while let Some(b) = crew.take().unwrap() {
            got.push(b)
        }
        assert_eq!(got, (0..40).collect::<Vec<u8>>());
        crew.give(vec![77]).unwrap();
        assert!(crew.take().is_err());
    }
}
