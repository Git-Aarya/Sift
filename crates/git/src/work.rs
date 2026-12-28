use super::*;
use std::collections::HashSet;
use windows::Win32::Security::Cryptography::*;

struct Hash(BCRYPT_HASH_HANDLE);
impl Drop for Hash {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyHash(self.0);
        }
    }
}
fn blob(data: &[u8], stop: &AtomicBool) -> Option<Id> {
    let mut out = [0; 20];
    let mut handle = BCRYPT_HASH_HANDLE::default();
    let header = format!("blob {}\0", data.len());
    unsafe {
        BCryptCreateHash(BCRYPT_SHA1_ALG_HANDLE, &mut handle, None, None, 0)
            .ok()
            .ok()?;
        let hash = Hash(handle);
        BCryptHashData(hash.0, header.as_bytes(), 0).ok().ok()?;
        for chunk in data.chunks(1 << 18) {
            if stop.load(Relaxed) {
                return None;
            }
            BCryptHashData(hash.0, chunk, 0).ok().ok()?;
        }
        BCryptFinishHash(hash.0, &mut out, 0).ok().ok()?;
    }
    Some(out)
}
fn changed(path: &Path, m: &fs::Metadata, e: &index::Entry, stop: &AtomicBool) -> bool {
    if e.skip || e.submodule {
        return false;
    }
    if link(m) {
        if !e.symlink {
            return true;
        }
        return fs::read_link(path)
            .ok()
            .and_then(|s| blob(s.to_string_lossy().replace('\\', "/").as_bytes(), stop))
            != Some(e.id);
    }
    if !m.is_file() {
        return true;
    }
    let ticks = m.last_write_time().saturating_sub(116444736000000000);
    if e.size as u64 == m.len()
        && ticks / 10000000 == e.secs as u64
        && (e.nanos == 0 || e.nanos as u64 == ticks % 10000000 * 100)
    {
        return false;
    }
    if m.len() > 64 << 20 {
        return true;
    }
    let Ok(mut data) = load(path, 64 << 20, stop) else {
        return true;
    };
    if blob(&data, stop) == Some(e.id) {
        return false;
    }
    if data.iter().take(8000).any(|&b| b == 0) {
        return true;
    }
    let mut n = 0;
    for i in 0..data.len() {
        if i % 65536 == 0 && stop.load(Relaxed) {
            return true;
        }
        if data[i] == b'\r' && data.get(i + 1) == Some(&b'\n') {
            continue;
        }
        data[n] = data[i];
        n += 1
    }
    n == data.len() || blob(&data[..n], stop) != Some(e.id)
}

fn nonempty(path: &Path, stop: &AtomicBool) -> bool {
    let Ok(dir) = fs::read_dir(path) else {
        return false;
    };
    let mut stack = vec![dir];
    while let Some(current) = stack.last_mut() {
        if stop.load(Relaxed) {
            return false;
        }
        match current.next() {
            None => {
                stack.pop();
            }
            Some(Ok(item)) => {
                let Ok(m) = item.metadata() else { continue };
                if link(&m) || !m.is_dir() {
                    return true;
                }
                if stack.len() < 256 {
                    if let Ok(children) = fs::read_dir(item.path()) {
                        stack.push(children)
                    }
                }
            }
            _ => (),
        }
    }
    false
}
/// What an untracked folder counts as, the way Git sees it: as nothing without files in it, and
/// as ignored when all of them are.
fn folder_state(
    dir: &Path,
    relative: &Path,
    rules: &mut ignore::Rules,
    depth: usize,
    stop: &AtomicBool,
) -> Result<Option<State>> {
    if depth == 256 {
        return Ok(Some(State::Untracked));
    }
    let Ok(children) = fs::read_dir(dir) else {
        return Ok(None);
    };
    let len = rules.len();
    rules.add(&dir.join(".gitignore"), &key(relative), stop);
    let mut found = None;
    for child in children.flatten() {
        check(stop)?;
        let Ok(meta) = child.metadata() else { continue };
        let path = relative.join(child.file_name());
        let folder = meta.is_dir() && !link(&meta);
        let state = if rules.ignored(&key(&path), folder, stop) {
            (!folder || nonempty(&child.path(), stop)).then_some(State::Ignored)
        } else if folder {
            folder_state(&child.path(), &path, rules, depth + 1, stop)?
        } else {
            Some(State::Untracked)
        };
        found = state.or(found);
        if state == Some(State::Untracked) {
            break;
        }
    }
    rules.truncate(len);
    Ok(found)
}
enum Task {
    Visit(PathBuf, bool),
    Leave(usize),
}
pub fn walk(
    result: &mut Status,
    mut index: index::Index,
    common: &Path,
    global: Option<&Path>,
    stop: &AtomicBool,
) -> Result<()> {
    let mut parents = HashSet::new();
    for name in index.files.keys() {
        check(stop)?;
        let mut rest = name.as_str();
        while let Some((dir, _)) = rest.rsplit_once('/') {
            if !parents.insert(dir.to_owned()) {
                break;
            }
            rest = dir
        }
    }
    let mut rules = ignore::Rules::default();
    if let Some(p) = global {
        rules.add(p, "", stop)
    }
    if let Some(p) = local(common, "info/exclude") {
        rules.add(&p, "", stop)
    }
    let mut todo = vec![Task::Visit(PathBuf::new(), false)];
    let mut nested = HashSet::new();
    while let Some(task) = todo.pop() {
        check(stop)?;
        let (relative, inherited) = match task {
            Task::Leave(n) => {
                rules.truncate(n);
                continue;
            }
            Task::Visit(p, v) => (p, v),
        };
        let dir = result.root.join(&relative);
        let children =
            fs::read_dir(&dir).map_err(|_| "Cannot read a folder in the working tree.")?;
        todo.push(Task::Leave(rules.len()));
        rules.add(&dir.join(".gitignore"), &key(&relative), stop);
        for child in children {
            check(stop)?;
            let child = child.map_err(|_| "Cannot read a working tree entry.")?;
            let name = child.file_name();
            if name.eq_ignore_ascii_case(".git") {
                continue;
            }
            let path = relative.join(name);
            let k = key(&path);
            let meta = child
                .metadata()
                .map_err(|_| "Cannot read file details in the working tree.")?;
            let folder = meta.is_dir() && !link(&meta);
            if let Some(e) = index.files.remove(&k) {
                let state = if e.conflict {
                    State::Conflict
                } else if e.added {
                    State::Added
                } else if e.staged || changed(&child.path(), &meta, &e, stop) {
                    State::Changed
                } else {
                    continue;
                };
                result.record(e.path, state, false);
                continue;
            }
            let ignored = inherited || rules.ignored(&k, folder, stop);
            if folder && parents.contains(&k) {
                if child.path().join(".git").symlink_metadata().is_ok() {
                    nested.insert(k);
                    result.record(path, State::Untracked, true)
                } else {
                    todo.push(Task::Visit(path, ignored))
                }
            } else {
                let state = match (folder, ignored) {
                    (false, false) => Some(State::Untracked),
                    (false, true) => Some(State::Ignored),
                    (true, true) => nonempty(&child.path(), stop).then_some(State::Ignored),
                    (true, false) => folder_state(&child.path(), &path, &mut rules, 0, stop)?,
                };
                if let Some(state) = state {
                    result.record(path, state, folder)
                }
            }
        }
    }
    for (k, e) in index.files {
        check(stop)?;
        if !nested.is_empty() && k.match_indices('/').any(|(i, _)| nested.contains(&k[..i])) {
            continue;
        }
        if e.conflict {
            result.record(e.path, State::Conflict, false)
        } else if !e.skip && !e.submodule {
            result.record(e.path, State::Deleted, false)
        }
    }
    Ok(())
}
