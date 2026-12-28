//! Telling later whether something is still the same file, and whether anybody worked on it since.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::*,
    System::SystemInformation::GetSystemTimeAsFileTime,
};

use super::{handle, open_link, surrogate, Error, File, MetadataExt};

/// What a file or folder was like at some moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    /// The drive, and the number of the file on it. It stays when the file is renamed or moved
    /// within the drive. Some network places have none.
    id: Option<(u64, u128)>,
    created: u64,
    modified: u64,
    size: u64,
    is_dir: bool,
}

impl Mark {
    /// Links are not followed.
    pub fn of(p: &Path) -> Result<Mark, Error> {
        Self::of_open(&open_link(p, 0x80)?)
    }

    pub(crate) fn of_open(f: &File) -> Result<Mark, Error> {
        let m = f.metadata()?;
        Ok(Mark {
            id: number(handle(f)),
            created: m.creation_time(),
            modified: m.last_write_time(),
            size: m.file_size(),
            is_dir: m.file_attributes() & 16 != 0,
        })
    }

    /// Whether it is the same file, whatever was done to what is in it. Programs that save by
    /// putting a new file in place of the old one pass on when it was created.
    pub fn is_same(&self, now: &Mark) -> bool {
        self.is_dir == now.is_dir && (self.id.is_some() && self.id == now.id || self.created != 0 && self.created == now.created)
    }

    /// Whether nobody changed it either. For a folder this only says that nothing was added to or
    /// removed from it directly.
    pub fn is_untouched(&self, now: &Mark) -> bool {
        self.is_same(now) && self.modified == now.modified && (self.is_dir || self.size == now.size)
    }
}

fn number(h: HANDLE) -> Option<(u64, u128)> {
    let mut id = FILE_ID_INFO::default();
    let size = size_of_val(&id) as u32;
    if unsafe { GetFileInformationByHandleEx(h, FileIdInfo, (&mut id as *mut FILE_ID_INFO).cast(), size) }.is_ok() {
        let n = u128::from_le_bytes(id.FileId.Identifier);
        return (n != 0).then_some((id.VolumeSerialNumber, n));
    }
    // Drives such as USB sticks only have the older kind.
    let mut old = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(h, &mut old).ok()? };
    let n = (old.nFileIndexHigh as u128) << 32 | old.nFileIndexLow as u128;
    (n != 0).then_some((old.dwVolumeSerialNumber as u64, n))
}

/// The time, the way files have it.
pub fn now() -> u64 {
    let t = unsafe { GetSystemTimeAsFileTime() };
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}

/// Finds something that was changed in, or added to, a file or folder after `since`. Looks at
/// everything in a folder, but doesn't follow links.
pub fn touched_since(root: &Path, since: u64, stop: &AtomicBool) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        let dir = m.file_attributes() & 16 != 0 && !surrogate(&p, &m).unwrap_or(true);
        if m.last_write_time() > since || m.creation_time() > since {
            // Rather the file that was added than the folder it is in.
            let newer = |e: &fs::DirEntry| e.metadata().is_ok_and(|m| m.creation_time() > since || m.last_write_time() > since);
            let inside = if dir { fs::read_dir(&p).ok().and_then(|d| d.flatten().find(newer)) } else { None };
            return Some(inside.map_or(p, |e| e.path()));
        }
        if dir {
            stack.extend(fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread::sleep, time::Duration};

    #[test]
    fn notices_what_happened_to_a_file() {
        let dir = std::env::temp_dir().join(format!("marks-{}", std::process::id()));
        fs::create_dir_all(dir.join("in/deeper")).unwrap();
        let f = dir.join("in/a.txt");
        fs::write(&f, "one").unwrap();
        let (before, tree) = (Mark::of(&f).unwrap(), Mark::of(&dir).unwrap());
        sleep(Duration::from_millis(40));
        let t = now();
        let idle = AtomicBool::new(false);
        assert_eq!(touched_since(&dir, t, &idle), None);
        assert!(before.is_untouched(&Mark::of(&f).unwrap()));

        // Another name is still the same file.
        let other = dir.join("in/b.txt");
        fs::rename(&f, &other).unwrap();
        assert!(before.is_untouched(&Mark::of(&other).unwrap()));
        fs::rename(&other, &f).unwrap();

        sleep(Duration::from_millis(40));
        fs::write(&f, "two!").unwrap();
        let now = Mark::of(&f).unwrap();
        assert!(before.is_same(&now) && !before.is_untouched(&now));
        assert_eq!(touched_since(&dir, t, &idle), Some(f.clone()));

        // One that only has the same name isn't.
        let strange = dir.join("in/deeper/a.txt");
        fs::write(&strange, "one").unwrap();
        assert!(!before.is_same(&Mark::of(&strange).unwrap()));
        assert!(tree.is_same(&Mark::of(&dir).unwrap()));
        fs::remove_dir_all(&dir).unwrap();
    }
}
