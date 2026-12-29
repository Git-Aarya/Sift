//! A folder that pretends to be a phone, to try things without one. Only debug builds have it, and
//! only show it when `SIFT_PHONE` names the folder. A file called `.locked` in it locks the phone.

use super::{denied, join, missing, safe_file_name, valid};
use crate::{http::io, Cancel, Caps, Error, Item, Progress, Provider, Result, Sink};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

pub struct Folder(pub PathBuf);

impl Folder {
    /// Like every phone, it takes a moment, and nothing works while it is locked.
    fn at(&self, id: &str, c: &Cancel) -> Result<PathBuf> {
        std::thread::sleep(Duration::from_millis(4));
        c.check()?;
        if self.0.join(".locked").exists() {
            return Err(Error::Offline("Unlock the phone, allow access to its files and choose \u{201c}File transfer\u{201d} instead of charging only.".into()));
        }
        if id
            .split('/')
            .any(|p| p == ".." || p.contains(['\\', ':']))
        {
            return Err(missing());
        }
        Ok(self.0.join(id.replace('/', "\\")))
    }
    fn item(parent: &str, path: &Path) -> Option<Item> {
        let name = path.file_name()?.to_string_lossy().into_owned();
        let m = fs::metadata(path).ok()?;
        let modified = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(Item {
            id: join(parent, &name),
            name,
            is_dir: m.is_dir(),
            size: (!m.is_dir()).then_some(m.len()),
            modified: modified.as_secs() as i64,
            ..Default::default()
        })
    }
    fn below(&self, id: &str, c: &Cancel) -> Result<Vec<Item>> {
        let dir = fs::read_dir(self.at(id, c)?).map_err(|_| missing())?;
        Ok(dir
            .flatten()
            .filter_map(|e| Self::item(id, &e.path()))
            .collect())
    }
    fn free(&self, parent: &str, name: &str, c: &Cancel) -> Result<PathBuf> {
        valid(name)?;
        let to = self.at(&join(parent, name), c)?;
        if to.exists() {
            return Err(Error::Denied(
                "There is something with this name on the device already.".into(),
            ));
        }
        Ok(to)
    }
}

impl Provider for Folder {
    fn caps(&self) -> Caps {
        Caps {
            search: true,
            upload: true,
            make_dir: true,
            rename: true,
            delete: true,
            for_good: true,
            pictures: true,
        }
    }
    fn list(&self, id: &str, c: &Cancel, sink: Sink) -> Result<()> {
        for some in self.below(id, c)?.chunks(50) {
            c.check()?;
            sink(some.to_vec());
        }
        Ok(())
    }
    fn search(&self, query: &str, c: &Cancel, sink: Sink) -> Result<()> {
        let mut dirs = vec![String::new()];
        while let Some(d) = dirs.pop() {
            for i in self.below(&d, c)? {
                if i.is_dir {
                    dirs.push(i.id.clone());
                }
                if i.name.to_lowercase().contains(&query.to_lowercase()) {
                    sink(vec![i]);
                }
            }
        }
        Ok(())
    }
    fn picture(&self, item: &Item, c: &Cancel) -> Result<Vec<u8>> {
        std::thread::sleep(Duration::from_millis(30));
        match item.name.rsplit('.').next() {
            Some("jpg" | "png") => fs::read(self.at(&item.id, c)?).map_err(io),
            _ => Err(Error::Unsupported),
        }
    }
    fn download(&self, item: &Item, dest: &Path, c: &Cancel, report: Progress) -> Result<()> {
        let n = fs::copy(self.at(&item.id, c)?, dest).map_err(|_| missing())?;
        report(n, item.size);
        c.check()
    }
    fn upload(&self, id: &str, file: &Path, c: &Cancel, report: Progress) -> Result<Item> {
        let name = safe_file_name(&file.file_name().ok_or_else(missing)?.to_string_lossy());
        let to = self.free(id, &name, c)?;
        let n = fs::copy(file, &to).map_err(io)?;
        report(n, Some(n));
        Self::item(id, &to).ok_or_else(missing)
    }
    fn make_dir(&self, id: &str, name: &str, c: &Cancel) -> Result<Item> {
        let to = self.free(id, name, c)?;
        fs::create_dir(&to).map_err(io)?;
        Self::item(id, &to).ok_or_else(missing)
    }
    fn rename(&self, item: &Item, name: &str, c: &Cancel) -> Result<Item> {
        let parent = item.id.rsplit_once('/').map_or("", |p| p.0);
        let to = self.free(parent, name, c)?;
        fs::rename(self.at(&item.id, c)?, &to).map_err(|_| missing())?;
        Self::item(parent, &to).ok_or_else(missing)
    }
    fn delete(&self, item: &Item, c: &Cancel) -> Result<()> {
        if item.id.is_empty() {
            return Err(denied());
        }
        let path = self.at(&item.id, c)?;
        if item.is_dir {
            fs::remove_dir_all(path).map_err(|_| missing())
        } else {
            fs::remove_file(path).map_err(|_| missing())
        }
    }
}
