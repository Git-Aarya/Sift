//! Drives, the usual user folders, synced cloud folders and Linux distributions.
//! Asking about a network drive can block for a long time, so call these on a worker thread.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::*;

use super::reg;
use super::wide::{until_null, Wide};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    pub root: PathBuf,
    pub label: String,
    pub kind: DriveKind,
    pub total: u64,
    pub free: u64,
    pub format: String,
}

impl Drive {
    pub fn letter(&self) -> char {
        self.root.to_string_lossy().chars().next().unwrap_or('?')
    }
    pub fn title(&self) -> String {
        let name = match (self.label.as_str(), self.kind) {
            ("", DriveKind::Fixed) => "Local disk",
            ("", DriveKind::Removable) => "USB drive",
            ("", DriveKind::Network) => "Network drive",
            ("", DriveKind::Optical) => "Disc drive",
            (l, _) => l,
        };
        format!("{name} ({}:)", self.letter())
    }
    pub fn used_part(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.total - self.free.min(self.total)) as f32 / self.total as f32
        }
    }
}

pub fn drives() -> Vec<Drive> {
    let bits = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|i| bits >> i & 1 == 1).filter_map(|i| drive(&format!("{}:\\", (b'A' + i) as char))).collect()
}

fn drive(root: &str) -> Option<Drive> {
    let w = Wide::new(root);
    // The numbers GetDriveTypeW returns.
    let kind = match unsafe { GetDriveTypeW(w.ptr()) } {
        2 => DriveKind::Removable,
        3 | 6 => DriveKind::Fixed,
        4 => DriveKind::Network,
        5 => DriveKind::Optical,
        _ => return None,
    };
    let (mut label, mut format) = ([0u16; 64], [0u16; 32]);
    let ready = unsafe { GetVolumeInformationW(w.ptr(), Some(&mut label), None, None, None, Some(&mut format)) }.is_ok();
    if !ready && kind != DriveKind::Network {
        // An empty card reader or disc drive.
        return None;
    }
    let (total, free) = space(Path::new(root)).unwrap_or((0, 0));
    Some(Drive { root: root.into(), label: until_null(&label), kind, total, free, format: until_null(&format) })
}

/// Total and free bytes on the drive that holds `path`.
pub fn space(path: &Path) -> Option<(u64, u64)> {
    let (mut free, mut total) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(Wide::path(path).ptr(), Some(&mut free), Some(&mut total), None) }.ok()?;
    Some((total, free))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Known {
    Home,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Music,
    Videos,
}

impl Known {
    pub const ALL: [Known; 7] = [Known::Home, Known::Desktop, Known::Documents, Known::Downloads, Known::Pictures, Known::Music, Known::Videos];

    /// Where the folder really is. People move these, often into OneDrive.
    pub fn path(self) -> Option<PathBuf> {
        let name = match self {
            Known::Home => return std::env::var_os("USERPROFILE").map(PathBuf::from),
            Known::Desktop => "Desktop",
            Known::Documents => "Personal",
            Known::Downloads => "{374DE290-123F-4565-9164-39C4925E467B}",
            Known::Pictures => "My Pictures",
            Known::Music => "My Music",
            Known::Videos => "My Video",
        };
        reg::text(reg::HKEY_CURRENT_USER, "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders", name).map(PathBuf::from).or_else(|| Known::Home.path().map(|h| h.join(self.title())))
    }
    pub fn title(self) -> &'static str {
        match self {
            Known::Home => "Home folder",
            Known::Desktop => "Desktop",
            Known::Documents => "Documents",
            Known::Downloads => "Downloads",
            Known::Pictures => "Pictures",
            Known::Music => "Music",
            Known::Videos => "Videos",
        }
    }
}

/// A folder some sync program keeps on this PC.
#[derive(Clone, Debug, PartialEq)]
pub struct Synced {
    pub name: String,
    pub path: PathBuf,
}

/// Finds OneDrive, Google Drive, Dropbox, iCloud and others, without knowing any of their APIs.
pub fn synced(drives: &[Drive]) -> Vec<Synced> {
    let mut out: Vec<Synced> = Vec::new();
    let mut add = |name: &str, path: PathBuf| {
        let same = |a: &Path, b: &Path| a.as_os_str().eq_ignore_ascii_case(b.as_os_str());
        if !name.is_empty() && path.is_dir() && !out.iter().any(|s| same(&s.path, &path)) {
            out.push(Synced { name: name.into(), path });
        }
    };
    // Sync programs add themselves to Explorer's sidebar here, with their name and folder.
    const SPACE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Desktop\\NameSpace";
    for id in reg::subkeys(reg::HKEY_CURRENT_USER, SPACE) {
        let class = format!("Software\\Classes\\CLSID\\{id}");
        let folder = reg::text(reg::HKEY_CURRENT_USER, &format!("{class}\\Instance\\InitPropertyBag"), "TargetFolderPath");
        if let Some(folder) = folder.filter(|f| !f.is_empty()) {
            let name = reg::text(reg::HKEY_CURRENT_USER, &class, "").or_else(|| reg::text(reg::HKEY_CURRENT_USER, &format!("{SPACE}\\{id}"), "")).unwrap_or_default();
            add(&name, folder.into());
        }
    }
    const ONEDRIVE: &str = "Software\\Microsoft\\OneDrive\\Accounts";
    for account in reg::subkeys(reg::HKEY_CURRENT_USER, ONEDRIVE) {
        if let Some(folder) = reg::text(reg::HKEY_CURRENT_USER, &format!("{ONEDRIVE}\\{account}"), "UserFolder") {
            let name = PathBuf::from(&folder).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "OneDrive".into());
            add(&name, folder.into());
        }
    }
    // Google Drive and pCloud mount a drive of their own.
    for d in drives {
        match d.label.as_str() {
            "Google Drive" => {
                let mine = d.root.join("My Drive");
                add("Google Drive", if mine.is_dir() { mine } else { d.root.clone() });
            }
            "pCloud Drive" => add("pCloud", d.root.clone()),
            _ => {}
        }
    }
    if let Some(home) = Known::Home.path() {
        for (name, dir) in [("Dropbox", "Dropbox"), ("iCloud Drive", "iCloudDrive"), ("Box", "Box"), ("Google Drive", "My Drive"), ("Nextcloud", "Nextcloud"), ("Proton Drive", "Proton Drive"), ("MEGA", "MEGA"), ("Syncthing", "Sync")] {
            add(name, home.join(dir));
        }
    }
    out
}

/// Installed Linux distributions, as (name, folder).
pub fn linux() -> Vec<(String, PathBuf)> {
    const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Lxss";
    let mut out: Vec<_> = reg::subkeys(reg::HKEY_CURRENT_USER, KEY)
        .into_iter()
        .filter_map(|id| reg::text(reg::HKEY_CURRENT_USER, &format!("{KEY}\\{id}"), "DistributionName"))
        // Docker's own machinery isn't somewhere anyone browses.
        .filter(|n| !n.starts_with("docker-desktop"))
        .map(|n| (n.clone(), PathBuf::from(format!("\\\\wsl.localhost\\{n}"))))
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_system_drive_and_home() {
        let all = drives();
        assert!(all.iter().any(|d| d.kind == DriveKind::Fixed && d.total > 0 && d.free <= d.total));
        assert!(Known::Downloads.path().is_some());
        assert!(Known::Home.path().unwrap().is_dir());
        for s in synced(&all) {
            assert!(s.path.is_dir());
        }
    }
}
