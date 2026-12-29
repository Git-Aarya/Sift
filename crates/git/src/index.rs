use super::*;
const BAD: &str = "The Git index is incomplete or damaged.";

pub struct Entry {
    pub path: PathBuf,
    pub id: Id,
    pub mode: u32,
    pub size: u32,
    pub secs: u32,
    pub nanos: u32,
    pub skip: bool,
    pub submodule: bool,
    pub conflict: bool,
    pub added: bool,
    pub staged: bool,
    pub symlink: bool,
}
#[derive(Default)]
pub struct Index {
    pub files: HashMap<String, Entry>,
    pub trees: HashMap<String, Id>,
}
pub fn read(git: &Path, stop: &AtomicBool) -> Result<Index> {
    let data = match load(&git.join("index"), 96 << 20, stop) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Index::default()),
        Err(_) => return Err("Cannot read the Git index or it is too large.".into()),
    };
    parse(&data, stop)
}

fn num(s: &[u8], i: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(
        s.get(i..i + 4).ok_or(BAD)?.try_into().map_err(|_| BAD)?,
    ))
}
fn parse(data: &[u8], stop: &AtomicBool) -> Result<Index> {
    if data.len() < 32 || &data[..4] != b"DIRC" {
        return Err(BAD.into());
    }
    let v = num(data, 4)?;
    if !(2..=4).contains(&v) {
        return Err("Unsupported Git index version.".into());
    }
    let count = num(data, 8)? as usize;
    let end = data.len() - 20;
    if count > 600000 || count > (end - 12) / 64 {
        return Err("The Git index is too large or invalid.".into());
    }
    let data = &data[..end];
    let mut out = Index::default();
    let mut pos = 12;
    let mut path = Vec::new();
    let mut total = 0;
    for _ in 0..count {
        check(stop)?;
        let start = pos;
        let meta = data.get(pos..pos + 62).ok_or(BAD)?;
        let flags = u16::from_be_bytes([meta[60], meta[61]]);
        pos += 62;
        let ext = if flags & 0x4000 != 0 {
            if v == 2 {
                return Err(BAD.into());
            }
            let extra = data.get(pos..pos + 2).ok_or(BAD)?;
            pos += 2;
            u16::from_be_bytes([extra[0], extra[1]])
        } else {
            0
        };
        if v == 4 {
            let mut remove = 0usize;
            loop {
                let b = *data.get(pos).ok_or(BAD)?;
                pos += 1;
                remove = (remove << 7) + (b & 127) as usize;
                if remove > path.len() {
                    return Err(BAD.into());
                }
                if b < 128 {
                    break;
                }
                remove += 1
            }
            path.truncate(path.len() - remove);
        } else {
            path.clear()
        }
        let len = data
            .get(pos..)
            .ok_or(BAD)?
            .iter()
            .take(32768)
            .position(|&c| c == 0)
            .ok_or(BAD)?;
        if path.len() + len > 32767 {
            return Err(BAD.into());
        }
        path.extend(&data[pos..pos + len]);
        total += path.len();
        // Parent lookup keys also occupy memory for each path component.
        total += path
            .iter()
            .enumerate()
            .filter(|(_, c)| **c == b'/')
            .map(|(i, _)| i)
            .sum::<usize>()
            / 4;
        if total > 64 << 20 {
            return Err("The Git index has too many long names.".into());
        }
        pos += len + 1;
        if v != 4 {
            pos = start + (pos - start).next_multiple_of(8)
        }
        let name = std::str::from_utf8(&path).map_err(|_| BAD)?;
        if name.matches('/').count() > 256
            || name.contains(['\\', ':'])
            || name
                .split('/')
                .any(|p| matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git"))
        {
            return Err(BAD.into());
        }
        let mode = num(meta, 24)?;
        let entry = Entry {
            mode,
            path: PathBuf::from(name.replace('/', "\\")),
            id: meta[40..60].try_into().map_err(|_| BAD)?,
            size: num(meta, 36)?,
            secs: num(meta, 8)?,
            nanos: num(meta, 12)?,
            skip: ext & 0x4000 != 0,
            staged: false,
            added: ext & 0x2000 != 0,
            submodule: mode & 0o170000 == 0o160000,
            conflict: flags & 0x3000 != 0,
            symlink: mode & 0o170000 == 0o120000,
        };
        out.files.insert(fold(name), entry);
    }
    while pos < end {
        check(stop)?;
        let kind = data.get(pos..pos + 4).ok_or(BAD)?;
        let len = num(data, pos + 4)? as usize;
        pos += 8;
        let body = data.get(pos..pos + len).ok_or(BAD)?;
        pos += len;
        match kind {
            b"link" => return Err("Split Git indexes are not supported.".into()),
            b"TREE" => {
                if cached(body, &mut out.trees, stop).is_none() {
                    out.trees.clear()
                }
            }
            s if s[0].is_ascii_uppercase() => (),
            _ => return Err("This repository requires an unsupported Git index extension.".into()),
        }
    }
    if pos != end {
        return Err(BAD.into());
    }
    Ok(out)
}

// Invalidated nodes still have a child count but no object id.
fn cached(mut buf: &[u8], trees: &mut HashMap<String, Id>, stop: &AtomicBool) -> Option<()> {
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut total = 0;
    let mut root = true;
    while !buf.is_empty() {
        if stop.load(Relaxed) || stack.len() > 256 || trees.len() > 200000 {
            return None;
        }
        while stack.last().is_some_and(|(_, n)| *n == 0) {
            stack.pop();
        }
        let len = buf.iter().take(32768).position(|&c| c == 0)?;
        let leaf = std::str::from_utf8(&buf[..len]).ok()?;
        let path = if let Some((prefix, children)) = stack.last_mut() {
            *children -= 1;
            if prefix.is_empty() {
                fold(leaf)
            } else {
                format!("{prefix}/{}", fold(leaf))
            }
        } else if root && leaf.is_empty() {
            root = false;
            String::new()
        } else {
            return None;
        };
        total += path.len();
        if total > 16 << 20 {
            return None;
        }
        buf = &buf[len + 1..];
        let end = buf.iter().take(64).position(|&c| c == b'\n')?;
        let (count, kids) = std::str::from_utf8(&buf[..end]).ok()?.split_once(' ')?;
        buf = &buf[end + 1..];
        if count.parse::<i64>().ok()? >= 0 {
            trees.insert(path.clone(), buf.get(..20)?.try_into().ok()?);
            buf = &buf[20..]
        }
        stack.push((path, kids.parse().ok()?));
    }
    stack.iter().all(|(_, n)| *n == 0).then_some(())
}
