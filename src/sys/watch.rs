//! Notices when something in a folder changes. Windows signals an event, which the message loop
//! waits on together with everything else, so watching costs no thread and no polling.

use std::path::Path;

use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Threading::{CreateEventW, ResetEvent};
use windows::Win32::System::IO::{CancelIo, GetOverlappedResult, OVERLAPPED};

use super::wide::Wide;

pub struct Watch {
    dir: HANDLE,
    // Windows writes to both of these while a watch is pending, so they must not move.
    io: Box<OVERLAPPED>,
    buf: Box<[u32; 1024]>,
    armed: bool,
}

// Only handles, and buffers that stay put. Nothing in it belongs to one thread until it is started.
unsafe impl Send for Watch {}

impl Watch {
    /// Opens a folder for watching, which may be slow. Nothing is noticed until [`Self::start`].
    pub fn new(path: &Path) -> Option<Self> {
        unsafe {
            let dir = CreateFileW(Wide::path(path).ptr(), FILE_LIST_DIRECTORY.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED, None).ok()?;
            let Ok(event) = CreateEventW(None, true, false, None) else {
                let _ = CloseHandle(dir);
                return None;
            };
            Some(Self { dir, io: Box::new(OVERLAPPED { hEvent: event, ..Default::default() }), buf: Box::new([0; 1024]), armed: false })
        }
    }

    /// Starts noticing changes. Call it on a thread that stays: Windows cancels a watch when the
    /// thread that started it ends.
    pub fn start(&mut self) {
        self.arm();
    }

    fn arm(&mut self) {
        let what = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_ATTRIBUTES | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
        self.armed = unsafe { ReadDirectoryChangesW(self.dir, self.buf.as_mut_ptr() as *mut _, 4096, false, what, None, Some(&mut *self.io), None) }.is_ok();
    }

    /// What the message loop waits on. None once the folder is gone.
    pub fn event(&self) -> Option<HANDLE> {
        self.armed.then_some(self.io.hEvent)
    }

    /// Whether something changed since the last call. Starts watching for the next change.
    pub fn changed(&mut self) -> bool {
        unsafe {
            let mut n = 0;
            if !self.armed {
                return false;
            }
            match GetOverlappedResult(self.dir, &*self.io, &mut n, false) {
                Ok(()) => {
                    let _ = ResetEvent(self.io.hEvent);
                    self.arm();
                    true
                }
                Err(e) if e.code() == ERROR_IO_INCOMPLETE.to_hresult() => false,
                Err(_) => {
                    // Deleted or unplugged. Reading it once more will say so.
                    self.armed = false;
                    true
                }
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            if self.armed {
                let _ = CancelIo(self.dir);
                let mut n = 0;
                // Wait until Windows has let go of the buffer before freeing it.
                let _ = GetOverlappedResult(self.dir, &*self.io, &mut n, true);
            }
            let _ = CloseHandle(self.dir);
            let _ = CloseHandle(self.io.hEvent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sees_a_new_file() {
        let dir = std::env::temp_dir().join(format!("watch-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut w = Watch::new(&dir).unwrap();
        w.start();
        assert!(!w.changed());
        for name in ["a", "b"] {
            std::fs::write(dir.join(name), "x").unwrap();
            let seen = (0..100).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(10));
                w.changed()
            });
            assert!(seen, "{name}");
        }
        drop(w);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(Watch::new(&dir).is_none());
    }
}
