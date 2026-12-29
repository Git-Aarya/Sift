//! Drives, the usual user folders, synced cloud folders and Linux distributions.
//! Asking about a network drive can block for a long time, so call these on a worker thread.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Ioctl::*;
use windows::Win32::System::IO::DeviceIoControl;

use super::list::{CLOUD_ONLY, PINNED, UNPINNED};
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
    /// A disk that is plugged in from outside. Windows calls the big ones "fixed" all the same.
    pub outside: bool,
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
    /// What still fits on it, where anything can be added at all.
    pub fn room(&self) -> Option<u64> {
        (self.total > 0 && self.kind != DriveKind::Optical).then_some(self.free)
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
    let outside = kind == DriveKind::Fixed && from_outside(root);
    Some(Drive { root: root.into(), label: until_null(&label), kind, total, free, format: until_null(&format), outside })
}

fn from_outside(root: &str) -> bool {
    let name = root.trim_end_matches('\\');
    if std::env::var("SystemDrive").is_ok_and(|s| s.eq_ignore_ascii_case(name)) {
        return false;
    }
    bus(name).is_some_and(|b| [BusTypeUsb, BusType1394].contains(&b))
}

/// What a disk is connected to.
fn bus(name: &str) -> Option<STORAGE_BUS_TYPE> {
    let q = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, ..Default::default() };
    let mut d = STORAGE_DEVICE_DESCRIPTOR::default();
    // Windows writes there even when nobody wants to know.
    let mut got = 0;
    unsafe {
        // Asking what it is needs no right to read it.
        let h = CreateFileW(Wide::new(format!("\\\\.\\{name}")).ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None).ok()?;
        let ok = DeviceIoControl(h, IOCTL_STORAGE_QUERY_PROPERTY, Some(&q as *const _ as _), size_of_val(&q) as u32, Some(&mut d as *mut _ as _), size_of_val(&d) as u32, Some(&mut got), None).is_ok();
        let _ = CloseHandle(h);
        ok.then_some(d.BusType)
    }
}

/// The drive a path is on, and the number Windows has for its kind. The drive itself isn't asked.
fn kind_of(p: &Path) -> Option<(String, u32)> {
    let b = p.as_os_str().as_encoded_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| {
        let root = format!("{}:\\", b[0] as char);
        let kind = unsafe { GetDriveTypeW(Wide::new(&root).ptr()) };
        (root, kind)
    })
}

/// Whether a path is on a disk that nobody takes away. Only there may something hold on to it.
pub fn stays(p: &Path) -> bool {
    kind_of(p).is_some_and(|(root, kind)| matches!(kind, 3 | 6) && !from_outside(&root))
}

/// Whether a path is on a network drive or a disc, which can take their time.
pub fn is_far(p: &Path) -> bool {
    kind_of(p).is_some_and(|k| matches!(k.1, 4 | 5))
}

/// Whether a drive has a letter right now, without asking the drive itself.
pub fn is_there(root: &Path) -> bool {
    let letter = root.as_os_str().as_encoded_bytes().first().map(u8::to_ascii_uppercase).filter(u8::is_ascii_uppercase);
    letter.is_some_and(|l| unsafe { GetLogicalDrives() } >> (l - b'A') & 1 == 1 && unsafe { GetDriveTypeW(Wide::new(format!("{}:\\", l as char)).ptr()) } > 1)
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
    /// Files in it can be only in the cloud, and Windows knows which.
    pub partly: bool,
}

/// Finds OneDrive, Google Drive, Dropbox, iCloud and others, without knowing any of their APIs.
pub fn synced(drives: &[Drive]) -> Vec<Synced> {
    let mut out: Vec<Synced> = Vec::new();
    let mut add = |name: &str, path: PathBuf| {
        let same = |a: &Path, b: &Path| a.as_os_str().eq_ignore_ascii_case(b.as_os_str());
        if !name.is_empty() && path.is_dir() && !out.iter().any(|s| same(&s.path, &path)) {
            let marks = PINNED | UNPINNED | CLOUD_ONLY;
            let partly = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_attributes() & marks != 0);
            out.push(Synced { name: name.into(), path, partly });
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
        for d in &all {
            assert!(is_there(&d.root) && stays(&d.root.join("x")) == (d.kind == DriveKind::Fixed && !d.outside), "{d:?}");
        }
        assert!(bus(&std::env::var("SystemDrive").unwrap()).is_some());
        assert!(stays(&Known::Home.path().unwrap()) && !stays(Path::new("\\\\nas\\a")) && !stays(Path::new("x")));
    }
}
