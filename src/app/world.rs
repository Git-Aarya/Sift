//! What this PC has: drives, user folders, synced cloud folders. Gathered on a worker thread,
//! because a sleeping disk or a missing network drive can take seconds to answer.

use std::path::{Path, PathBuf};

use connect::phone::{self, Phone};

use crate::sys::drives::{self, Drive, DriveKind, Known, Synced};

#[derive(Default, Clone, PartialEq)]
pub struct World {
    pub drives: Vec<Drive>,
    pub known: Vec<(Known, PathBuf)>,
    pub synced: Vec<Synced>,
    pub linux: Vec<(String, PathBuf)>,
    /// Phones, cameras and players on a cable.
    pub phones: Vec<Phone>,
}

impl World {
    /// The part that is always quick, for the very first frame.
    pub fn quick() -> Self {
        Self { known: Known::ALL.iter().filter_map(|&k| k.path().map(|p| (k, p))).collect(), linux: drives::linux(), ..Default::default() }
    }
    pub fn look() -> Self {
        let mut w = Self::quick();
        w.drives = drives::drives();
        w.synced = drives::synced(&w.drives);
        w.phones = phone::list();
        w
    }
    pub fn known(&self, k: Known) -> Option<&Path> {
        self.known.iter().find(|(a, _)| *a == k).map(|(_, p)| p.as_path())
    }
    pub fn drive_of(&self, p: &Path) -> Option<&Drive> {
        self.drives.iter().find(|d| p.starts_with(&d.root))
    }
    /// On a drive that people unplug.
    pub fn is_removable(&self, p: &Path) -> bool {
        self.drive_of(p).is_some_and(|d| d.kind == DriveKind::Removable || d.outside)
    }
    /// Somewhere that can disappear or be slow, so nothing should wait for it.
    pub fn is_slow(&self, p: &Path) -> bool {
        p.as_os_str().as_encoded_bytes().starts_with(b"\\\\")
            || match self.drive_of(p) {
                Some(d) => matches!(d.kind, DriveKind::Network | DriveKind::Optical),
                // The very first folder is opened before anybody has looked at the drives.
                None => self.drives.is_empty() && drives::is_far(p),
            }
    }
}
