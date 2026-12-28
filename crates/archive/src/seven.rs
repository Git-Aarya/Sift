//! Writing 7Z files. Windows can do that too, but only with one thread, which takes minutes for
//! what is done in seconds here. All of the compressing is still left to its library.
//!
//! Small files are put together in blocks and large ones are cut into several. Getting one of them
//! out again only takes reading the block it is in.

use super::*;
use blocks::{sum, Crew, Lzma, Xz};
use flate2::Crc;
use std::collections::VecDeque;

/// Numbers take one to nine bytes. The first one says how many follow.
fn number(out: &mut Vec<u8>, v: u64) {
    let more = (0..8).find(|n| v >> (7 * (n + 1)) == 0).unwrap_or(8);
    let high = if more < 8 { (v >> (8 * more)) as u8 } else { 0 };
    out.push(!(0xffu32 >> more) as u8 | high);
    out.extend(&v.to_le_bytes()[..more])
}
/// One bit for each, the highest first.
fn bits(out: &mut Vec<u8>, all: impl Iterator<Item = bool>) {
    let all: Vec<bool> = all.collect();
    out.extend(all.chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, v)| b | (*v as u8) << (7 - i))))
}

/// Files that are compressed as one.
#[derive(Default)]
struct Group {
    /// Size and checksum of each file.
    files: Vec<(u64, u32)>,
    packed: u64,
    dictionary: Option<u8>,
}
impl Group {
    fn size(&self) -> u64 {
        self.files.iter().map(|f| f.0).sum()
    }
}
/// Where the packed data is, and how it was packed.
fn streams(out: &mut Vec<u8>, from: u64, groups: &[Group], files: bool) {
    out.push(6);
    number(out, from);
    number(out, groups.len() as u64);
    out.push(9);
    groups.iter().for_each(|g| number(out, g.packed));
    out.extend([0, 7, 11]);
    number(out, groups.len() as u64);
    out.push(0);
    for g in groups {
        match g.dictionary {
            Some(d) => out.extend([1, 0x21, 0x21, 1, d]),
            None => out.extend([1, 1, 0]),
        }
    }
    out.push(12);
    groups.iter().for_each(|g| number(out, g.size()));
    if !files {
        out.extend([10, 1]);
        groups.iter().for_each(|g| out.extend(g.files[0].1.to_le_bytes()))
    }
    out.push(0);
    if files {
        out.extend([8, 13]);
        groups.iter().for_each(|g| number(out, g.files.len() as u64));
        out.push(9);
        groups.iter().for_each(|g| g.files[..g.files.len() - 1].iter().for_each(|f| number(out, f.0)));
        out.extend([10, 1]);
        groups.iter().for_each(|g| g.files.iter().for_each(|f| out.extend(f.1.to_le_bytes())));
        out.push(0)
    }
    out.push(0)
}
fn header(input: &[Source], groups: &[Group]) -> Vec<u8> {
    let mut out = vec![1];
    if !groups.is_empty() {
        out.push(4);
        streams(&mut out, 0, groups, true)
    }
    out.push(5);
    number(&mut out, input.len() as u64);
    let mut add = |kind: u8, data: Vec<u8>| {
        out.push(kind);
        number(&mut out, data.len() as u64);
        out.extend(data)
    };
    let empty = |s: &&Source| s.entry.size == 0;
    if input.iter().any(|s| empty(&s)) {
        let mut b = vec![];
        bits(&mut b, input.iter().map(|s| empty(&s)));
        add(14, b);
        let mut b = vec![];
        bits(&mut b, input.iter().filter(empty).map(|s| !s.entry.is_dir));
        add(15, b)
    }
    let mut names = vec![0];
    input.iter().for_each(|s| s.entry.path.encode_utf16().chain([0]).for_each(|c| names.extend(c.to_le_bytes())));
    add(17, names);
    let mut times = vec![1, 0];
    input.iter().for_each(|s| times.extend(((s.entry.modified.max(0) as u64 + 11_644_473_600) * 10_000_000).to_le_bytes()));
    add(20, times);
    let mut kinds = vec![1, 0];
    input.iter().for_each(|s| kinds.extend(if s.entry.is_dir { 16u32 } else { 32 }.to_le_bytes()));
    add(21, kinds);
    out.extend([0, 0]);
    out
}

/// A block on its way. What came in is known before it is compressed.
struct Block {
    size: u64,
    name: String,
    /// The last one of its group.
    last: bool,
}
struct Pack<'a> {
    out: io::BufWriter<File>,
    crew: Crew<(Vec<u8>, Option<u8>)>,
    waiting: VecDeque<Block>,
    groups: Vec<Group>,
    /// The number of the group that the next block belongs to.
    at: usize,
    store: bool,
    meter: Meter<'a>,
}
impl Pack<'_> {
    fn give(&mut self, block: Vec<u8>, name: &str, last: bool) -> Result<()> {
        self.waiting.push_back(Block { size: block.len() as u64, name: name.into(), last });
        let done = self.crew.give(block)?;
        self.write(done).map(|_| ())
    }
    fn write(&mut self, done: Option<(Vec<u8>, Option<u8>)>) -> Result<bool> {
        let (Some((bytes, dictionary)), Some(b)) = (done, self.waiting.front()) else { return Ok(false) };
        let g = &mut self.groups[self.at];
        self.out.write_all(&bytes)?;
        g.packed += bytes.len() as u64;
        g.dictionary = g.dictionary.max(dictionary);
        if b.last {
            if !self.store {
                self.out.write_all(&[0])?;
                g.packed += 1
            }
            self.at += 1
        }
        self.meter.step(b.size, &b.name)?;
        self.waiting.pop_front();
        Ok(true)
    }
}

pub fn create(dest: &Path, mut input: Vec<Source>, level: Level, ctl: &Control) -> Result<Vec<PathBuf>> {
    // Files of the same kind next to each other, because they have the most in common.
    let kind = |s: &Source| s.entry.path.rsplit('/').next().and_then(|n| n.rsplit_once('.')).map(|n| n.1.to_ascii_lowercase()).unwrap_or_default();
    input.sort_by_cached_key(|s| if s.entry.is_dir { (false, String::new()) } else { (true, kind(s)) });
    let total = input.iter().map(|s| s.entry.size).sum();
    let store = level == Level::Store;
    let how = Lzma::new(level, total);
    let mut out = io::BufWriter::with_capacity(1 << 17, File::create_new(dest)?);
    out.write_all(&[0; 32])?;
    let crew = Crew::new(how.hands, move |b: Vec<u8>| if store { Ok((b, None)) } else { Xz::new(&b, how.preset).map(|x| (x.lzma2().to_vec(), Some(x.dictionary))) });
    let mut p = Pack { out, crew, waiting: VecDeque::new(), groups: vec![], at: 0, store, meter: Meter { ctl, done: AtomicU64::new(0), total } };
    let mut block: Vec<u8> = vec![];
    for s in input.iter().filter(|s| s.entry.size > 0) {
        ctl.check()?;
        let e = &s.entry;
        if !block.is_empty() && block.len() as u64 + e.size > how.block as u64 {
            p.give(std::mem::take(&mut block), &e.path, true)?
        }
        if block.is_empty() {
            p.groups.push(Group::default())
        }
        let mut f = File::open(&s.path).map_err(|e| reading(&s.path, e))?;
        let mut crc = Crc::new();
        let mut left = e.size;
        while left > 0 {
            ctl.check()?;
            // There is always more to come here, so this one isn't the last of its group.
            if block.len() == how.block {
                p.give(std::mem::take(&mut block), &e.path, false)?
            }
            let (from, n) = (block.len(), left.min((how.block - block.len()) as u64).min(1 << 22));
            let got = (&mut f).take(n).read_to_end(&mut block).map_err(|e| reading(&s.path, e))?;
            if got == 0 {
                return Err(changed(&s.path));
            }
            crc.update(&block[from..]);
            left -= got as u64
        }
        let group = p.groups.last_mut().ok_or_else(bad)?;
        group.files.push((e.size, crc.sum()))
    }
    if !block.is_empty() {
        p.give(block, "", true)?
    }
    while let Some(done) = p.crew.take()? {
        p.write(Some(done))?;
    }
    let Pack { mut out, groups, .. } = p;
    let mut head = header(&input, &groups);
    let mut from: u64 = groups.iter().map(|g| g.packed).sum();
    // The list of names can be large as well.
    if !store && head.len() > 200 {
        let x = Xz::new(&head, 6)?;
        out.write_all(x.lzma2())?;
        out.write_all(&[0])?;
        let group = Group { files: vec![(head.len() as u64, u32::from_le_bytes(sum(&head)))], packed: x.lzma2().len() as u64 + 1, dictionary: Some(x.dictionary) };
        let mut short = vec![23];
        streams(&mut short, from, std::slice::from_ref(&group), false);
        from += group.packed;
        head = short
    }
    out.write_all(&head)?;
    let mut start = from.to_le_bytes().to_vec();
    start.extend((head.len() as u64).to_le_bytes());
    start.extend(sum(&head));
    out.rewind()?;
    out.write_all(b"7z\xbc\xaf\x27\x1c\0\x04")?;
    out.write_all(&sum(&start))?;
    out.write_all(&start)?;
    out.flush()?;
    out.get_ref().sync_all()?;
    not_the_same(&input, ctl)
}

#[cfg(test)]
#[test]
fn numbers() {
    let of = |v| {
        let mut b = vec![];
        number(&mut b, v);
        b
    };
    assert_eq!(of(0), [0]);
    assert_eq!(of(127), [127]);
    assert_eq!(of(128), [0x80, 128]);
    assert_eq!(of(0x3fff), [0xbf, 0xff]);
    assert_eq!(of(0x4000), [0xc0, 0, 0x40]);
    assert_eq!(of(0x123456), [0xd2, 0x56, 0x34]);
    assert_eq!(of(1 << 48), [0xfd, 0, 0, 0, 0, 0, 0]);
    assert_eq!(of(1 << 55), [0xfe, 0, 0, 0, 0, 0, 0, 0x80]);
    assert_eq!(of(1 << 56), [0xff, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(of(u64::MAX), [0xff; 9]);
    let mut b = vec![];
    bits(&mut b, [true, false, false, false, false, false, false, true, true].into_iter());
    assert_eq!(b, [0x81, 0x80]);
}
