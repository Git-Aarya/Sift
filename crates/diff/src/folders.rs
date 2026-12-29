use super::*;
use std::{
    cmp::Ordering,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    sync::atomic::Ordering::Relaxed,
};
use windows::Win32::{Globalization::CompareStringOrdinal, Storage::FileSystem::*};

fn check(stop: &AtomicBool) -> io::Result<()> {
    if stop.load(Relaxed) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Comparison stopped.",
        ))
    } else {
        Ok(())
    }
}
fn wide(name: &OsStr) -> Vec<u16> {
    name.encode_wide().collect()
}
fn cmp(a: &[u16], b: &[u16]) -> Ordering {
    unsafe { CompareStringOrdinal(a, b, true).0.cmp(&2) }
}
fn inside(a: &Path, b: &Path) -> bool {
    let mut p = a.components();
    b.components().all(|part| {
        p.next()
            .is_some_and(|v| cmp(&wide(v.as_os_str()), &wide(part.as_os_str())).is_eq())
    })
}
fn natural(mut x: &[u16], mut y: &[u16]) -> Ordering {
    let digit = |v: &u16| (48..=57).contains(v);
    let mut tie = Ordering::Equal;
    while !x.is_empty() && !y.is_empty() {
        let numeric = digit(&x[0]);
        if numeric != digit(&y[0]) {
            return cmp(&x[..1], &y[..1]);
        }
        let end = |s: &[u16]| {
            s.iter()
                .position(|v| digit(v) != numeric)
                .unwrap_or(s.len())
        };
        let (a, b) = (&x[..end(x)], &y[..end(y)]);
        let order = if numeric {
            tie = tie.then(a.len().cmp(&b.len()));
            let leading = |s: &[u16]| s.iter().take_while(|&&c| c == 48).count();
            let (a, b) = (&a[leading(a)..], &b[leading(b)..]);
            a.len().cmp(&b.len()).then(a.cmp(b))
        } else {
            cmp(a, b)
        };
        if !order.is_eq() {
            return order;
        }
        x = &x[a.len()..];
        y = &y[b.len()..];
    }
    x.len().cmp(&y.len()).then(tie)
}

struct Item {
    path: PathBuf,
    name: OsString,
    key: Vec<u16>,
    side: Option<Side>,
    flags: u32,
    /// A symbolic link or a junction. What OneDrive looks after has a reparse point as well.
    link: bool,
}
impl Item {
    fn dir(&self) -> bool {
        self.flags & FILE_ATTRIBUTE_DIRECTORY.0 != 0
    }
    fn cloud(&self) -> bool {
        self.flags
            & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
                | FILE_ATTRIBUTE_RECALL_ON_OPEN.0
                | FILE_ATTRIBUTE_OFFLINE.0)
            != 0
    }
}
fn children(dir: Option<&Path>, how: Folders, stop: &AtomicBool) -> io::Result<Vec<Item>> {
    let Some(path) = dir else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for item in fs::read_dir(path)? {
        check(stop)?;
        let item = item?;
        let meta = item.metadata().ok();
        let flags = meta.as_ref().map_or(0, |m| m.file_attributes());
        if !how.hidden && flags & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0 {
            continue;
        }
        let link = item.file_type().is_ok_and(|t| t.is_symlink());
        let name = item.file_name();
        let key = wide(&name);
        let side = meta.map(|m| Side {
            size: m.file_size(),
            modified: m.last_write_time(),
        });
        out.push(Item {
            path: item.path(),
            name,
            key,
            flags,
            side,
            link,
        });
    }
    out.sort_unstable_by(|a, b| cmp(&a.key, &b.key));
    Ok(out)
}

type Pair = (Option<Item>, Option<Item>);
fn first(pair: &Pair) -> &Item {
    // The merge only emits rows with at least one side.
    match pair {
        (Some(a), _) | (_, Some(a)) => a,
        _ => unreachable!(),
    }
}
fn merge(a: Vec<Item>, b: Vec<Item>) -> Vec<Pair> {
    let mut x = a.into_iter().peekable();
    let mut y = b.into_iter().peekable();
    let mut rows = Vec::new();
    loop {
        match (x.peek(), y.peek()) {
            (None, None) => break,
            (Some(_), None) => rows.push((x.next(), None)),
            (None, Some(_)) => rows.push((None, y.next())),
            (Some(a), Some(b)) => match cmp(&a.key, &b.key) {
                Ordering::Less => rows.push((x.next(), None)),
                Ordering::Greater => rows.push((None, y.next())),
                Ordering::Equal => rows.push((x.next(), y.next())),
            },
        }
    }
    rows.sort_unstable_by(|a, b| {
        let (a, b) = (first(a), first(b));
        b.dir().cmp(&a.dir()).then_with(|| natural(&a.key, &b.key))
    });
    rows
}

fn bytes(a: &Path, b: &Path, buffer: &mut [u8], stop: &AtomicBool) -> io::Result<bool> {
    let open = |p: &Path| {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN.0)
            .open(p)
    };
    let (mut x, mut y) = (open(a)?, open(b)?);
    let (left, right) = buffer.split_at_mut(buffer.len() / 2);
    loop {
        check(stop)?;
        let n = x.read(left)?;
        if n == 0 {
            return Ok(y.read(&mut right[..1])? == 0);
        }
        y.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}
fn compare(
    row: &Pair,
    how: Folders,
    buffer: &mut [u8],
    stop: &AtomicBool,
) -> Result<State, &'static str> {
    use State::*;
    let (a, b) = match row {
        (Some(a), Some(b)) => (a, b),
        (None, _) => return Ok(OnlyRight),
        _ => return Ok(OnlyLeft),
    };
    let (x, y) = a.side.zip(b.side).ok_or("The details couldn\u{2019}t be read.")?;
    if a.dir() != b.dir() {
        return Err("A file on one side and a folder on the other.");
    }
    if a.link || b.link {
        if a.link != b.link {
            return Ok(Different);
        }
        let read = |i: &Item| fs::read_link(&i.path).map_err(|_| "The link couldn\u{2019}t be read.");
        return Ok(if read(a)?.as_os_str() == read(b)?.as_os_str() {
            Same
        } else {
            Different
        });
    }
    let likely = x.size == y.size && x.modified.abs_diff(y.modified) <= 20_000_000;
    if a.cloud() || b.cloud() {
        return if likely || a.dir() {
            Ok(Same)
        } else if x.size != y.size {
            Ok(Different)
        } else {
            Err("Only in the cloud, so its contents weren\u{2019}t compared.")
        };
    }
    if a.dir() {
        return Ok(Same);
    }
    if x.size != y.size {
        return Ok(Different);
    }
    if likely && !how.contents {
        return Ok(Same);
    }
    let same = bytes(&a.path, &b.path, buffer, stop).map_err(|_| "One of the two couldn\u{2019}t be read.")?;
    Ok(if same { Same } else { Different })
}

enum Work {
    Visit(PathBuf, Box<Pair>),
    Finish(usize),
}
fn list(
    path: &Path,
    a: Option<&Path>,
    b: Option<&Path>,
    how: Folders,
    stop: &AtomicBool,
    todo: &mut Vec<Work>,
) -> io::Result<()> {
    let pairs = merge(children(a, how, stop)?, children(b, how, stop)?);
    for pair in pairs.into_iter().rev() {
        check(stop)?;
        todo.push(Work::Visit(path.join(&first(&pair).name), Box::new(pair)))
    }
    Ok(())
}

/// Compare two disjoint folder trees in parent-first order. Cancellation returns Interrupted.
pub fn folders(
    left: &Path,
    right: &Path,
    how: Folders,
    tell: &mut dyn FnMut(usize, &Path),
    stop: &AtomicBool,
) -> io::Result<Vec<Entry>> {
    check(stop)?;
    let a = left.canonicalize()?;
    let b = right.canonicalize()?;
    if inside(&a, &b) || inside(&b, &a) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose separate folders. Neither folder can contain the other.",
        ));
    }
    let mut todo = Vec::new();
    list(Path::new(""), Some(&a), Some(&b), how, stop, &mut todo)?;
    let mut out: Vec<Entry> = Vec::new();
    let mut buffer = vec![0; 512 * 1024];
    while let Some(work) = todo.pop() {
        check(stop)?;
        match work {
            Work::Finish(index) => {
                if out[index].state == State::Same
                    && out[index + 1..].iter().any(|e| e.state != State::Same)
                {
                    out[index].state = State::Different;
                }
            }
            Work::Visit(path, pair) => {
                tell(out.len(), &path);
                let (a, b) = (pair.0.as_ref(), pair.1.as_ref());
                let result = compare(&pair, how, &mut buffer, stop);
                let dir = first(&pair).dir();
                let mut entry = Entry {
                    path,
                    dir,
                    state: result.unwrap_or(State::Unclear),
                    left: a.and_then(|i| i.side),
                    right: b.and_then(|i| i.side),
                    why: result.err().map(String::from),
                };
                if dir
                    && result.is_ok()
                    && ![a, b].into_iter().flatten().any(|i| i.cloud() || i.link)
                {
                    todo.push(Work::Finish(out.len()));
                    if list(
                        &entry.path,
                        a.map(|i| i.path.as_path()),
                        b.map(|i| i.path.as_path()),
                        how,
                        stop,
                        &mut todo,
                    )
                    .is_err()
                    {
                        check(stop)?;
                        entry.state = State::Unclear;
                        entry.why = Some("The folder couldn\u{2019}t be opened.".into())
                    }
                }
                out.push(entry)
            }
        }
    }
    check(stop)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn placeholders_and_inaccessible_files() {
        let item = |flags, size, modified| {
            Some(Item {
                path: PathBuf::new(),
                name: OsString::new(),
                key: Vec::new(),
                side: Some(Side { size, modified }),
                flags,
                link: false,
            })
        };
        let compare_pair = |a, b| {
            compare(
                &(a, b),
                Folders {
                    contents: true,
                    hidden: false,
                },
                &mut [0; 32],
                &AtomicBool::new(false),
            )
        };
        let flags = FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 | FILE_ATTRIBUTE_REPARSE_POINT.0;
        assert_eq!(
            compare_pair(item(flags, 4, 1), item(0, 4, 20_000_001)),
            Ok(State::Same)
        );
        assert_eq!(
            compare_pair(item(flags, 4, 1), item(0, 4, 20_000_002)),
            Err("Only in the cloud, so its contents weren\u{2019}t compared.")
        );
        assert_eq!(
            compare_pair(item(flags, 4, 1), item(0, 3, 1)),
            Ok(State::Different)
        );
        assert!(compare_pair(item(0, 4, 1), item(0, 4, 1)).is_err());
    }
}
