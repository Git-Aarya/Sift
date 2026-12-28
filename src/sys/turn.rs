//! Things that only one window may do at a time.

use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

use super::wide::Wide;

/// Held by the window whose turn it is. It belongs to the thread that took it.
pub struct Turn(HANDLE);

impl Turn {
    /// Waits for it up to `ms` milliseconds. Where settings are kept somewhere else, others may do
    /// the same at the same time.
    pub fn take(what: &str, at: &Path, ms: u32) -> Option<Self> {
        Self::get(what, at, ms, || false)
    }

    /// Waits for it as long as `go_on` says so.
    pub fn wait(what: &str, at: &Path, go_on: impl Fn() -> bool) -> Option<Self> {
        Self::get(what, at, 100, go_on)
    }

    fn get(what: &str, at: &Path, ms: u32, again: impl Fn() -> bool) -> Option<Self> {
        let at = at.to_string_lossy().to_lowercase().bytes().fold(5381u64, |a, b| a.wrapping_mul(33) ^ b as u64);
        unsafe {
            let h = CreateMutexW(None, false, Wide::new(format!("Local\\Sift {what} {at:x}")).ptr()).ok()?;
            loop {
                match WaitForSingleObject(h, ms) {
                    // Whoever had it before may have been stopped in the middle, which leaves it to us.
                    WAIT_OBJECT_0 | WAIT_ABANDONED => return Some(Self(h)),
                    WAIT_TIMEOUT if again() => {}
                    _ => break,
                }
            }
            let _ = CloseHandle(h);
        }
        None
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}
