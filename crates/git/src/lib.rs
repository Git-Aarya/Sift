//! What Git knows about a folder, read straight from the files in `.git`.
//!
//! The `git` program is never started: a repository's own settings can make it run other programs,
//! and just looking at a downloaded folder must be safe.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// From least to most important: a folder shows the most important state of what's in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum State {
    Ignored,
    Untracked,
    Added,
    Changed,
    Deleted,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    /// The folder with `.git` in it.
    pub root: PathBuf,
    /// `None` when a commit is checked out instead of a branch.
    pub branch: Option<String>,
    /// First seven characters of the current commit. Empty before the first one.
    pub commit: String,
    /// Only files that aren't unchanged, by path relative to `root`. A folder nobody has added yet
    /// is one entry, without what's in it.
    pub files: HashMap<PathBuf, State>,
    /// Prepared case-insensitive file and folder states.
    #[doc(hidden)]
    pub lookup: HashMap<String, State>,
}

mod ignore;
mod index;
mod objects;
#[cfg(test)]
mod tests;
mod work;
use std::{
    fs,
    io::{self, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    sync::atomic::Ordering::Relaxed,
};
use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

type Id = [u8; 20];
type Result<T> = std::result::Result<T, String>;
fn check(stop: &AtomicBool) -> Result<()> {
    if stop.load(Relaxed) {
        Err("Inspection stopped.".into())
    } else {
        Ok(())
    }
}
fn fold(s: &str) -> String {
    s.replace('\\', "/").to_uppercase()
}
fn key(path: &Path) -> String {
    let p = path.to_string_lossy();
    if let Some(t) = p.strip_prefix(r"\\?\UNC\") {
        return fold(&format!("//{t}"));
    }
    fold(p.strip_prefix(r"\\?\").unwrap_or(&p))
        .trim_end_matches('/')
        .to_owned()
}

impl Status {
    /// Unchanged files deliberately have no entry, even under a changed parent.
    pub fn of(&self, path: &Path) -> Option<State> {
        let value = key(path);
        if let Some(&state) = self.lookup.get(&value) {
            return Some(state);
        }
        let mut rest = value.as_str();
        while let Some((parent, _)) = rest.rsplit_once('/') {
            if let Some(&s) = self.lookup.get(&rest[..parent.len() + 1]) {
                return Some(s);
            }
            rest = parent;
        }
        None
    }
    fn record(&mut self, path: PathBuf, state: State, dir: bool) {
        let absolute = key(&self.root.join(&path));
        if dir && matches!(state, State::Untracked | State::Ignored) {
            self.lookup.insert(format!("{absolute}/"), state);
        }
        let mut p = absolute.as_str();
        let root = key(&self.root);
        loop {
            let old = self.lookup.entry(p.to_string()).or_insert(state);
            *old = (*old).max(state);
            if state == State::Ignored || p.len() <= root.len() {
                break;
            }
            let Some((parent, _)) = p.rsplit_once('/') else {
                break;
            };
            p = parent;
        }
        self.files.insert(path, state);
    }
}

/// Links and junctions. Files that OneDrive keeps online look similar to Windows, but are files.
fn link(m: &fs::Metadata) -> bool {
    m.file_type().is_symlink()
}
fn open(p: &Path) -> io::Result<fs::File> {
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(p)?;
    let meta = f.metadata()?;
    if link(&meta) || !meta.is_file() {
        return Err(io::Error::other("Not a regular file."));
    }
    Ok(f)
}
fn load(path: &Path, max: usize, stop: &AtomicBool) -> io::Result<Vec<u8>> {
    let mut file = open(path)?;
    if file.metadata()?.len() > max as u64 {
        return Err(io::Error::other("File is too large."));
    }
    let mut data = Vec::new();
    let mut buf = [0; 16384];
    loop {
        if stop.load(Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(data);
        }
        if data.len() + n > max {
            return Err(io::Error::other("File is too large."));
        }
        data.extend(&buf[..n])
    }
}
fn small(p: &Path) -> Option<String> {
    let data = load(p, 32768, &AtomicBool::new(false)).ok()?;
    Some(
        std::str::from_utf8(&data)
            .ok()?
            .trim_end_matches(['\r', '\n'])
            .to_owned(),
    )
}

// Repository-controlled pointers may name local worktrees. Avoid device paths and network shares.
fn local(base: &Path, text: &str) -> Option<PathBuf> {
    let path = Path::new(text);
    if text.is_empty()
        || text.contains(['\0', '\r', '\n'])
        || text.starts_with(['\\', '/'])
        || text.contains(':')
            && (!path.is_absolute()
                || text.as_bytes().get(1) != Some(&b':')
                || text.as_bytes()[2..].contains(&b':'))
    {
        return None;
    }
    let full = std::path::absolute(base.join(path)).ok()?;
    if full
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .any(|p| p.symlink_metadata().is_ok_and(|m| link(&m)))
    {
        return None;
    }
    Some(full)
}

/// Find the nearest working tree without opening its index.
pub fn root(dir: &Path) -> Option<PathBuf> {
    for p in dir.ancestors() {
        let marker = p.join(".git");
        if let Ok(m) = marker.symlink_metadata() {
            if !link(&m)
                && (m.is_dir()
                    || m.is_file() && small(&marker).is_some_and(|s| s.starts_with("gitdir: ")))
            {
                return Some(p.to_owned());
            }
        }
        if p.parent().is_none() || p.has_root() && p.file_name().is_none() {
            break;
        }
    }
    None
}
fn id(bytes: &[u8]) -> Option<Id> {
    if bytes.len() != 40 {
        return None;
    }
    let mut out = [0; 20];
    for (i, pair) in bytes.chunks_exact(2).enumerate() {
        out[i] = ((pair[0] as char).to_digit(16)? * 16 + (pair[1] as char).to_digit(16)?) as u8;
    }
    Some(out)
}
fn hex(id: &Id) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(40);
    for byte in id {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
struct Repo {
    git: PathBuf,
    common: PathBuf,
}
impl Repo {
    fn resolve(dir: &Path) -> Result<Self> {
        let dot = dir.join(".git");
        let git = if dot.is_dir() {
            dot
        } else {
            small(&dot)
                .and_then(|s| local(dir, s.strip_prefix("gitdir: ")?))
                .ok_or("Cannot find the Git folder.")?
        };
        let common = match small(&git.join("commondir")) {
            Some(s) => local(&git, &s).ok_or("Cannot find the shared Git folder.")?,
            None => git.clone(),
        };
        Ok(Self { git, common })
    }
    fn head(&self, stop: &AtomicBool) -> Result<(Option<String>, Option<Id>)> {
        let mut value = small(&self.git.join("HEAD")).ok_or("Cannot read Git HEAD.")?;
        let mut branch = None;
        for _ in 0..8 {
            let Some(name) = value.strip_prefix("ref: ") else {
                let hash = id(value.trim().as_bytes())
                    .ok_or("This Git revision is not a SHA-1 identifier.")?;
                return Ok((branch, Some(hash)));
            };
            if !name.starts_with("refs/")
                || name.contains(['\\', ':', '\0'])
                || name.split('/').any(|s| matches!(s, "" | "." | ".."))
            {
                return Err("Invalid Git reference.".into());
            }
            if branch.is_none() {
                branch = name.strip_prefix("refs/heads/").map(String::from)
            }
            let path = local(&self.common, name).ok_or("Invalid Git reference path.")?;
            if let Some(next) = small(&path) {
                value = next;
                continue;
            }
            let packed = match load(&self.common.join("packed-refs"), 32 << 20, stop) {
                Ok(v) => v,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(_) => return Err("Cannot read Git references.".into()),
            };
            for line in packed.split(|&c| c == b'\n') {
                check(stop)?;
                if line.get(41..) == Some(name.as_bytes()) {
                    return Ok((
                        branch,
                        Some(id(&line[..40]).ok_or("Invalid packed revision.")?),
                    ));
                }
            }
            return Ok((branch, None));
        }
        Err("Too many nested Git references.".into())
    }
}
fn read(dir: &Path, stop: &AtomicBool, global: Option<&Path>) -> Result<Status> {
    check(stop)?;
    let root = root(dir).ok_or("This folder is not in a Git repository.")?;
    let repo = Repo::resolve(&root)?;
    if let Ok(config) = load(&repo.common.join("config"), 1 << 20, stop) {
        if String::from_utf8_lossy(&config).lines().any(|l| {
            l.split_once('=').is_some_and(|(k, v)| {
                k.trim().eq_ignore_ascii_case("objectformat")
                    && v.trim().trim_matches('"').eq_ignore_ascii_case("sha256")
            })
        }) {
            return Err("SHA-256 repositories are not supported.".into());
        }
    }
    let (branch, head) = repo.head(stop)?;
    let mut result = Status {
        root,
        branch,
        commit: head.map(|oid| hex(&oid)[..7].into()).unwrap_or_default(),
        ..Default::default()
    };
    let mut index = index::read(&repo.git, stop)?;
    objects::added(&repo.common, head, &mut index, stop);
    check(stop)?;
    work::walk(&mut result, index, &repo.common, global, stop)?;
    Ok(result)
}

/// Read the working tree and repository directly. Cancellation discards partial results.
pub fn status(dir: &Path, stop: &AtomicBool) -> Option<std::result::Result<Status, String>> {
    if stop.load(Relaxed) {
        return None;
    }
    let global = ignore::global();
    let result = read(dir, stop, global.as_deref());
    (!stop.load(Relaxed)).then_some(result)
}
