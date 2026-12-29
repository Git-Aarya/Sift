//! Finding files with the same contents.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Files that are byte for byte the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    /// Size of one of them.
    pub size: u64,
    pub files: Vec<PathBuf>,
}

use super::{
    fs, handle, plain, surrogate, thread, threads, File, GetFileInformationByHandle, MetadataExt,
    Ordering, BY_HANDLE_FILE_INFORMATION,
};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Read, Seek, SeekFrom},
    sync::atomic::AtomicUsize,
};
const BLOCK: usize = 16384;
fn available(p: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    let f = File::options()
        .read(true)
        .share_mode(1)
        .custom_flags(0x00200000)
        .open(p)?;
    if f.metadata()?.file_attributes() & 0x441000 != 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(f)
}
fn digest(path: &Path, size: u64, sample: bool, c: &AtomicBool) -> io::Result<u64> {
    use std::hash::{DefaultHasher, Hasher};
    let mut f = available(path)?;
    let mut hash = DefaultHasher::new();
    let mut buf = [0; BLOCK];
    if sample && size > 3 * BLOCK as u64 {
        for offset in [0, (size - BLOCK as u64) / 2, size - BLOCK as u64] {
            f.seek(SeekFrom::Start(offset))?;
            f.read_exact(&mut buf)?;
            hash.write(&buf)
        }
    } else {
        while !c.load(Ordering::Relaxed) {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.write(&buf[..n])
        }
    }
    Ok(hash.finish())
}
fn equal(a: &Path, b: &Path, size: u64, c: &AtomicBool) -> io::Result<bool> {
    let mut a = available(a)?;
    let mut b = available(b)?;
    if a.metadata()?.len() != size || b.metadata()?.len() != size {
        return Ok(false);
    }
    let mut x = [0; BLOCK];
    let mut y = [0; BLOCK];
    loop {
        if c.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}
pub fn find(
    root: &Path,
    min_size: u64,
    c: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Sync),
    found: &mut dyn FnMut(Set),
) {
    let mut stack = vec![root.to_path_buf()];
    let mut sizes = HashMap::<u64, Vec<PathBuf>>::new();
    let mut seen = HashSet::new();
    while let Some(p) = stack.pop() {
        if c.load(Ordering::Relaxed) {
            return;
        }
        let Ok(m) = fs::symlink_metadata(&p) else {
            continue;
        };
        if m.file_attributes() & 0x441000 != 0 || surrogate(&p, &m).unwrap_or(true) {
            continue;
        }
        if m.is_dir() {
            if let Ok(children) = fs::read_dir(&p) {
                stack.extend(children.flatten().map(|e| e.path()))
            }
            continue;
        }
        if m.len() == 0 || m.len() < min_size {
            continue;
        }
        sizes.entry(m.len()).or_default().push(p);
    }
    let mut candidates = vec![];
    for (size, paths) in sizes.into_iter().filter(|(_, v)| v.len() > 1) {
        for p in paths {
            if c.load(Ordering::Relaxed) {
                return;
            }
            let Ok(f) = available(&p) else { continue };
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // Another name of the same file is no copy. Some network drives give every file the
            // same number, which says nothing.
            if unsafe { GetFileInformationByHandle(handle(&f), &mut info) }.is_err()
                || (info.nFileIndexHigh | info.nFileIndexLow) != 0
                    && !seen.insert((
                        info.dwVolumeSerialNumber,
                        info.nFileIndexHigh,
                        info.nFileIndexLow,
                    ))
            {
                continue;
            }
            candidates.push((p, size));
        }
    }
    let total = candidates.len() as u64;
    let mut done = 0;
    progress(0, total);
    for sample in [true, false] {
        let next = AtomicUsize::new(0);
        let mut groups = HashMap::<(u64, u64), Vec<(PathBuf, u64)>>::new();
        thread::scope(|scope| {
            let mut jobs = vec![];
            for _ in 0..threads(root).min(candidates.len()) {
                jobs.push(scope.spawn(|| {
                    let mut hashes = vec![];
                    while !c.load(Ordering::Relaxed) {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some((p, size)) = candidates.get(i) else {
                            break;
                        };
                        if let Ok(hash) = digest(p, *size, sample, c) {
                            hashes.push((i, hash))
                        }
                    }
                    hashes
                }))
            }
            for job in jobs {
                for (i, hash) in job.join().unwrap_or_default() {
                    let (p, size) = &candidates[i];
                    groups
                        .entry((*size, hash))
                        .or_default()
                        .push((p.clone(), *size))
                }
            }
        });
        if c.load(Ordering::Relaxed) {
            return;
        }
        candidates.clear();
        for ((size, _), mut paths) in groups {
            if paths.len() < 2 {
                done += paths.len() as u64;
                continue;
            }
            if sample {
                candidates.extend(paths);
                continue;
            }
            while let Some((p, _)) = paths.pop() {
                if c.load(Ordering::Relaxed) {
                    return;
                }
                let mut files = vec![plain(&p)];
                paths.retain(|(q, _)| {
                    if equal(&p, q, size, c).unwrap_or(false) {
                        files.push(plain(q));
                        false
                    } else {
                        true
                    }
                });
                done += files.len() as u64;
                if files.len() > 1 {
                    files.sort();
                    found(Set { size, files })
                }
                progress(done, total)
            }
        }
        progress(done, total)
    }
    if !c.load(Ordering::Relaxed) {
        progress(total, total)
    }
}
