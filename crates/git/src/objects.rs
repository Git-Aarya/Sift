//! Read just the commit and trees needed to tell which paths are new in the index.
use super::*;
use flate2::read::ZlibDecoder;
use std::io::{Seek, SeekFrom};

const MAX: usize = 16 << 20;
struct Pack {
    file: fs::File,
    index: fs::File,
    count: u64,
}
fn bytes<const N: usize>(reader: &mut impl Read) -> Option<[u8; N]> {
    let mut buf = [0; N];
    reader.read_exact(&mut buf).ok()?;
    Some(buf)
}
fn at<const N: usize>(file: &mut fs::File, pos: u64) -> Option<[u8; N]> {
    file.seek(SeekFrom::Start(pos)).ok()?;
    bytes(file)
}
impl Pack {
    fn open(path: &Path) -> Option<Self> {
        let mut index = open(path).ok()?;
        if &bytes::<8>(&mut index)? != b"\xfftOc\0\0\0\x02" {
            return None;
        }
        let count = u32::from_be_bytes(at(&mut index, 1028)?) as u64;
        if index.metadata().ok()?.len() < 1032 + 28 * count + 40 {
            return None;
        }
        let mut file = open(&path.with_extension("pack")).ok()?;
        if &bytes::<4>(&mut file)? != b"PACK" {
            return None;
        }
        Some(Self { file, index, count })
    }
    fn find(&mut self, oid: &Id) -> Option<u64> {
        let mut lo = 0;
        let mut hi = self.count;
        while lo < hi {
            let mid = (lo + hi) / 2;
            let got: Id = at(&mut self.index, 1032 + mid * 20)?;
            match got.cmp(oid) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let offset =
                        u32::from_be_bytes(at(&mut self.index, 1032 + self.count * 24 + mid * 4)?);
                    if offset < 0x80000000 {
                        return Some(offset as u64);
                    }
                    let idx = (offset & 0x7fffffff) as u64;
                    if idx >= self.count {
                        return None;
                    }
                    return Some(u64::from_be_bytes(at(
                        &mut self.index,
                        1032 + self.count * 28 + idx * 8,
                    )?));
                }
            }
        }
        None
    }
}
struct Store<'a> {
    paths: Vec<PathBuf>,
    packs: Vec<Pack>,
    stop: &'a AtomicBool,
    budget: usize,
}
enum Source {
    Id(Id),
    Packed(usize, u64),
}
fn inflate(file: &mut fs::File, limit: usize, stop: &AtomicBool) -> Option<Vec<u8>> {
    let mut z = ZlibDecoder::new(file.take((MAX * 2) as u64));
    let mut data = Vec::new();
    let mut buf = [0; 16384];
    while !stop.load(Relaxed) {
        let n = z.read(&mut buf).ok()?;
        if n == 0 {
            return Some(data);
        }
        if data.len() + n > limit {
            return None;
        }
        data.extend(&buf[..n])
    }
    None
}
impl<'a> Store<'a> {
    fn new(common: &Path, stop: &'a AtomicBool) -> Self {
        let mut paths: Vec<_> = local(common, "objects").into_iter().collect();
        let mut packs = Vec::new();
        let mut i = 0;
        while i < paths.len() && !stop.load(Relaxed) {
            let dir = paths[i].clone();
            i += 1;
            if let Some(text) = local(&dir, "info/alternates").and_then(|p| small(&p)) {
                for line in text.lines() {
                    if paths.len() >= 16 || stop.load(Relaxed) {
                        break;
                    }
                    if let Some(p) = local(&dir, line) {
                        if !paths.contains(&p) {
                            paths.push(p)
                        }
                    }
                }
            }
            if let Some(files) = local(&dir, "pack").and_then(|p| fs::read_dir(p).ok()) {
                for item in files.flatten() {
                    if packs.len() >= 256 || stop.load(Relaxed) {
                        break;
                    }
                    let p = item.path();
                    if p.extension().is_some_and(|s| s == "idx") {
                        if let Some(pack) = Pack::open(&p) {
                            packs.push(pack)
                        }
                    }
                }
            }
        }
        Self {
            paths,
            packs,
            stop,
            budget: 128 << 20,
        }
    }
    fn read(&mut self, oid: Id, kind: u8) -> Option<Vec<u8>> {
        let mut next = Source::Id(oid);
        let mut chain = Vec::new();
        let mut size = 0;
        let mut data = loop {
            if chain.len() > 64 || self.stop.load(Relaxed) || self.budget == 0 {
                return None;
            }
            let (i, offset) = match next {
                Source::Packed(i, o) => (i, o),
                Source::Id(hash) => {
                    let name = hex(&hash);
                    if let Some(mut f) = self.paths.iter().find_map(|dir| {
                        let prefix = dir.join(&name[..2]);
                        if link(&prefix.symlink_metadata().ok()?) {
                            return None;
                        }
                        open(&prefix.join(&name[2..])).ok()
                    }) {
                        let mut bytes = inflate(&mut f, MAX, self.stop)?;
                        let end = bytes.iter().take(64).position(|&b| b == 0)?;
                        let header = std::str::from_utf8(&bytes[..end]).ok()?;
                        let n = header
                            .strip_prefix(if kind == 1 { "commit " } else { "tree " })?
                            .parse::<usize>()
                            .ok()?;
                        if bytes.len() != end + 1 + n {
                            return None;
                        }
                        bytes.drain(..=end);
                        break bytes;
                    }
                    self.packs
                        .iter_mut()
                        .enumerate()
                        .find_map(|(i, p)| p.find(&hash).map(|pos| (i, pos)))?
                }
            };
            let f = &mut self.packs.get_mut(i)?.file;
            let [mut b] = at(f, offset)?;
            let ty = (b >> 4) & 7;
            let mut len = (b & 15) as usize;
            let mut shift = 4;
            while b & 128 != 0 {
                if shift > 25 {
                    return None;
                }
                [b] = bytes(f)?;
                len |= ((b & 127) as usize) << shift;
                shift += 7;
            }
            if len > MAX {
                return None;
            }
            match ty {
                6 => {
                    [b] = bytes(f)?;
                    let mut dist = (b & 127) as u64;
                    while b & 128 != 0 {
                        [b] = bytes(f)?;
                        dist = dist
                            .checked_add(1)?
                            .checked_mul(128)?
                            .checked_add((b & 127) as u64)?;
                    }
                    if dist == 0 {
                        return None;
                    }
                    next = Source::Packed(i, offset.checked_sub(dist)?)
                }
                7 => next = Source::Id(bytes(f)?),
                _ if ty == kind => {
                    let v = inflate(f, len, self.stop)?;
                    if v.len() != len {
                        return None;
                    }
                    break v;
                }
                _ => return None,
            }
            size += len;
            if size > 32 << 20 {
                return None;
            }
            let delta = inflate(f, len, self.stop)?;
            if delta.len() != len {
                return None;
            }
            chain.push(delta);
        };
        while let Some(delta) = chain.pop() {
            data = apply(&data, &delta, self.stop)?;
        }
        self.budget = self.budget.checked_sub(data.len().max(128))?;
        Some(data)
    }
}
fn number(it: &mut std::slice::Iter<'_, u8>) -> Option<usize> {
    let mut n = 0;
    for shift in [0, 7, 14, 21] {
        let b = *it.next()?;
        n |= ((b & 127) as usize) << shift;
        if b < 128 {
            return Some(n);
        }
    }
    None
}
fn apply(base: &[u8], delta: &[u8], stop: &AtomicBool) -> Option<Vec<u8>> {
    let mut it = delta.iter();
    if number(&mut it)? != base.len() {
        return None;
    }
    let size = number(&mut it)?;
    if size > MAX {
        return None;
    }
    let mut out = Vec::new();
    while let Some(&op) = it.next() {
        if stop.load(Relaxed) || op == 0 {
            return None;
        }
        let chunk = if op & 128 == 0 {
            let (add, rest) = it.as_slice().split_at_checked(op as usize)?;
            it = rest.iter();
            add
        } else {
            let mut fields = [0; 8];
            for (i, b) in fields[..7].iter_mut().enumerate() {
                if op & (1 << i) != 0 {
                    *b = *it.next()?
                }
            }
            let start = u32::from_le_bytes(fields[..4].try_into().ok()?) as usize;
            let mut len = u32::from_le_bytes(fields[4..].try_into().ok()?) as usize;
            if len == 0 {
                len = 65536
            }
            base.get(start..start.checked_add(len)?)?
        };
        if out.len() + chunk.len() > size {
            return None;
        }
        out.extend(chunk)
    }
    (out.len() == size).then_some(out)
}

enum Tree {
    Missing,
    Same,
    Unknown,
    Items(HashMap<String, (u32, Id)>),
}
/// The mode as Git reads it. Old trees hold other permissions, of which only one bit counts.
fn canonical(mode: u32) -> u32 {
    match mode & 0o170000 {
        0o100000 if mode & 0o100 != 0 => 0o100755,
        0o100000 => 0o100644,
        kind => kind,
    }
}
fn tree(store: &mut Store<'_>, oid: Id) -> Option<Tree> {
    let data = store.read(oid, 2)?;
    let mut list = HashMap::new();
    let mut buf = &data[..];
    while !buf.is_empty() {
        if list.len() > 200000 || store.stop.load(Relaxed) {
            return None;
        }
        let end = buf.iter().take(32768).position(|&b| b == 0)?;
        let (mode, name) = std::str::from_utf8(&buf[..end]).ok()?.split_once(' ')?;
        let hash = buf.get(end + 1..end + 21)?.try_into().ok()?;
        list.insert(fold(name), (canonical(u32::from_str_radix(mode, 8).ok()?), hash));
        buf = &buf[end + 21..]
    }
    Some(Tree::Items(list))
}

pub fn added(common: &Path, head: Option<Id>, index: &mut index::Index, stop: &AtomicBool) {
    let Some(commit) = head else {
        for entry in index.files.values_mut() {
            entry.added = true
        }
        return;
    };
    if index.files.is_empty() {
        return;
    }
    let mut store = Store::new(common, stop);
    let Some(oid) = store
        .read(commit, 1)
        .and_then(|c| id(c.strip_prefix(b"tree ")?.get(..40)?))
    else {
        return;
    };
    if index.trees.get("") == Some(&oid) {
        return;
    }
    let Some(root) = tree(&mut store, oid) else {
        return;
    };
    let mut dirs = HashMap::from([(String::new(), root)]);
    for (key, entry) in &mut index.files {
        if stop.load(Relaxed) {
            return;
        }
        let mut parent = "";
        for (i, _) in key.match_indices('/') {
            let path = &key[..i];
            if !dirs.contains_key(path) {
                let child = &key[if parent.is_empty() {
                    0
                } else {
                    parent.len() + 1
                }..i];
                let node = match dirs.get(parent) {
                    Some(Tree::Items(items)) => match items.get(child) {
                        Some((0o40000, oid)) if index.trees.get(path) == Some(oid) => Tree::Same,
                        Some((0o40000, oid)) => tree(&mut store, *oid).unwrap_or(Tree::Unknown),
                        _ => Tree::Missing,
                    },
                    Some(Tree::Missing) => Tree::Missing,
                    _ => break,
                };
                dirs.insert(path.to_owned(), node);
            }
            parent = path;
            if !matches!(dirs.get(path), Some(Tree::Items(_))) {
                break;
            }
        }
        let leaf = key.rsplit('/').next().unwrap_or_default();
        entry.added |= match dirs.get(parent) {
            Some(Tree::Items(items)) => match items.get(leaf) {
                Some((mode, oid)) if *mode != 0o40000 => {
                    entry.staged = *oid != entry.id || *mode != canonical(entry.mode);
                    false
                }
                _ => true,
            },
            Some(Tree::Missing) => true,
            _ => false,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, time::SystemTime};
    fn compress(data: &[u8]) -> Vec<u8> {
        let mut writer = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    }
    #[test]
    fn staged_executable_bit() {
        let dir = std::env::temp_dir().join(format!("sift-mode-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let git = dir.join(".git");
        let object = |id: Id, kind: &str, data: &[u8]| {
            let name = hex(&id);
            let folder = git.join("objects").join(&name[..2]);
            fs::create_dir_all(&folder).unwrap();
            let mut bytes = format!("{kind} {}\0", data.len()).into_bytes();
            bytes.extend(data);
            fs::write(folder.join(&name[2..]), compress(&bytes)).unwrap();
        };
        object([1; 20], "commit", format!("tree {}\n\nsample\n", hex(&[2; 20])).as_bytes());
        // In the last commit, and in what is about to be the next one. Old programs wrote 664.
        let cases = [("100644", 0o100755u32, true), ("100755", 0o100644, true), ("100664", 0o100644, false), ("100775", 0o100755, false), ("120000", 0o120000, false)];
        for (was, is, staged) in cases {
            let mut tree = format!("{was} x\0").into_bytes();
            tree.extend([3; 20]);
            object([2; 20], "tree", &tree);
            let mut data = b"DIRC\0\0\0\x02\0\0\0\x01".to_vec();
            data.resize(12 + 64 + 20, 0);
            data[36..40].copy_from_slice(&is.to_be_bytes());
            data[52..72].copy_from_slice(&[3; 20]);
            data[73] = 1;
            data[74] = b'x';
            fs::write(git.join("index"), data).unwrap();
            let stop = AtomicBool::new(false);
            let mut index = index::read(&git, &stop).unwrap();
            added(&git, Some([1; 20]), &mut index, &stop);
            assert_eq!(index.files["X"].staged, staged, "{was}");
        }
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn delta_chains() {
        let dir = std::env::temp_dir().join(format!(
            "pack-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let pack = dir.join("objects/pack");
        fs::create_dir_all(&pack).unwrap();
        let mut data = b"PACK\0\0\0\x02\0\0\0\x03".to_vec();
        let mut offsets = Vec::new();
        offsets.push(data.len() as u32);
        data.push(0x23);
        data.extend(compress(b"abc"));
        offsets.push(data.len() as u32);
        // Offset delta copies all three bytes, then adds one.
        data.extend([0x66, (offsets[1] - offsets[0]) as u8]);
        data.extend(compress(&[3, 4, 0x90, 3, 1, b'd']));
        offsets.push(data.len() as u32);
        // Reference delta copies the last two bytes from the previous result.
        data.push(0x75);
        data.extend([2; 20]);
        data.extend(compress(&[4, 2, 0x91, 2, 2]));
        let mut idx = b"\xfftOc\0\0\0\x02".to_vec();
        idx.resize(1028, 0);
        idx.extend(3u32.to_be_bytes());
        for n in 1..=3 {
            idx.extend([n; 20])
        }
        idx.extend([0; 12]);
        for start in offsets {
            idx.extend(start.to_be_bytes())
        }
        idx.extend([0; 40]);
        fs::write(pack.join("example.idx"), idx).unwrap();
        fs::write(pack.join("example.pack"), data).unwrap();
        let stop = AtomicBool::new(false);
        let mut db = Store::new(&dir, &stop);
        assert_eq!(db.read([3; 20], 2).unwrap(), b"cd");
        assert!(apply(b"abc", &[3, 2, 0x91, 3, 2], &stop).is_none());
        drop(db);
        fs::remove_dir_all(dir).unwrap()
    }
}
