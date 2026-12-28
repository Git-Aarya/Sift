//! Where the contents of files from OneDrive and other sync programs are kept: always on this PC,
//! or only in the cloud until somebody opens them.

use std::ffi::c_void;
use std::path::Path;

use windows::core::{s, w, HRESULT, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::sys::wide::Wide;

/// What `CF_PIN_STATE` calls them.
#[derive(Clone, Copy)]
enum State {
    /// The sync program decides.
    Free = 0,
    Here = 1,
    Cloud = 2,
}

type SetPin = unsafe extern "system" fn(HANDLE, i32, u32, *mut c_void) -> HRESULT;
/// The simplest answer is only the number of the folder that is synced.
type RootInfo = unsafe extern "system" fn(PCWSTR, i32, *mut i64, u32, *mut u32) -> HRESULT;
/// Everything in a folder as well.
const RECURSE: u32 = 1;

/// Tells the sync program where a file or a folder should be. It moves the contents by itself.
/// `None` leaves that to the program again.
pub fn keep(p: &Path, here: Option<bool>) -> Result<(), String> {
    let state = here.map_or(State::Free, |h| if h { State::Here } else { State::Cloud });
    unsafe {
        // Not every version of Windows has it.
        let dll = LoadLibraryW(w!("cldapi.dll")).ok();
        let find = |name| dll.and_then(|m| GetProcAddress(m, name));
        let (Some(set), Some(root)) = (find(s!("CfSetPinState")), find(s!("CfGetSyncRootInfoByPath"))) else { return Err("This version of Windows can\u{2019}t do that.".into()) };
        let set = std::mem::transmute::<unsafe extern "system" fn() -> isize, SetPin>(set);
        let root = std::mem::transmute::<unsafe extern "system" fn() -> isize, RootInfo>(root);
        // Windows would mark any other file, too.
        let mut id = 0i64;
        if root(Wide::path(p).ptr(), 0, &mut id, 8, &mut 0).is_err() {
            return Err("No sync program looks after this file.".into());
        }
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let r = CreateFileW(Wide::path(p).ptr(), FILE_READ_DATA.0 | FILE_WRITE_ATTRIBUTES.0, share, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None).and_then(|h| {
            let r = set(h, state as i32, if p.is_dir() { RECURSE } else { 0 }, std::ptr::null_mut());
            let _ = CloseHandle(h);
            r.ok()
        });
        r.map_err(|e| match WIN32_ERROR((e.code().0 & 0xffff) as u32) {
            ERROR_ACCESS_DENIED => "You may not change this file.".into(),
            ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING => "The sync program isn\u{2019}t running.".into(),
            _ => super::shell::plain(&e),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::MetadataExt;

    use super::*;
    use crate::sys::list::{PINNED, UNPINNED};

    #[repr(C)]
    struct Registration {
        size: u32,
        name: *const u16,
        version: *const u16,
        root_id: *const c_void,
        root_len: u32,
        file_id: *const c_void,
        file_len: u32,
        provider: windows::core::GUID,
    }
    #[repr(C)]
    struct Policies {
        size: u32,
        hydration: [u16; 2],
        population: [u16; 2],
        in_sync: u32,
        hard_link: u32,
        placeholders: u32,
    }

    /// A folder that Windows takes for one of a sync program, until it is dropped.
    struct Root(std::path::PathBuf);

    unsafe fn get<F: Copy>(name: windows::core::PCSTR) -> F {
        let f = GetProcAddress(LoadLibraryW(w!("cldapi.dll")).unwrap(), name).unwrap();
        std::mem::transmute_copy(&f)
    }

    impl Root {
        fn new(name: &str) -> Option<Self> {
            let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("sub")).unwrap();
            std::fs::write(dir.join("a.txt"), "hello").unwrap();
            std::fs::write(dir.join("sub").join("b.txt"), "hello").unwrap();
            type Register = unsafe extern "system" fn(windows::core::PCWSTR, *const Registration, *const Policies, u32) -> HRESULT;
            type Convert = unsafe extern "system" fn(HANDLE, *const c_void, u32, u32, *mut i64, *mut c_void) -> HRESULT;
            unsafe {
                let (n, v, id) = (Wide::new("Sift test"), Wide::new("1"), *b"test");
                let r = Registration { size: std::mem::size_of::<Registration>() as u32, name: n.ptr().0, version: v.ptr().0, root_id: id.as_ptr() as _, root_len: 4, file_id: std::ptr::null(), file_len: 0, provider: windows::core::GUID::from_u128(0x5e1f_7e57_0000_4000_8000_0000_0000_0001) };
                let p = Policies { size: std::mem::size_of::<Policies>() as u32, hydration: [2, 0], population: [3, 0], in_sync: 0, hard_link: 0, placeholders: 0 };
                let made = get::<Register>(s!("CfRegisterSyncRoot"))(Wide::new(&dir).ptr(), &r, &p, 0);
                if made.is_err() {
                    println!("skipped: {made:?}");
                    let _ = std::fs::remove_dir_all(&dir);
                    return None;
                }
                let root = Root(dir.clone());
                for f in [dir.join("sub"), dir.join("a.txt"), dir.join("sub").join("b.txt")] {
                    let h = CreateFileW(Wide::path(&f).ptr(), FILE_READ_DATA.0 | FILE_WRITE_DATA.0, FILE_SHARE_READ, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None).unwrap();
                    let r = get::<Convert>(s!("CfConvertToPlaceholder"))(h, id.as_ptr() as _, 4, 1, std::ptr::null_mut(), std::ptr::null_mut());
                    let _ = CloseHandle(h);
                    r.ok().unwrap();
                }
                Some(root)
            }
        }
        fn attrs(&self, p: &str) -> u32 {
            std::fs::symlink_metadata(self.0.join(p)).unwrap().file_attributes()
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            type Unregister = unsafe extern "system" fn(windows::core::PCWSTR) -> HRESULT;
            let r = unsafe { get::<Unregister>(s!("CfUnregisterSyncRoot"))(Wide::new(&self.0).ptr()) };
            let _ = std::fs::remove_dir_all(&self.0);
            assert!(r.is_ok() && !self.0.exists());
        }
    }

    #[test]
    fn files_stay_where_they_should() {
        let Some(r) = Root::new("cloud-test") else { return };
        keep(&r.0.join("a.txt"), Some(true)).unwrap();
        assert_eq!(r.attrs("a.txt") & (PINNED | UNPINNED), PINNED);
        assert_eq!(crate::sys::list::read(&r.0, &mut |_| true).unwrap().entries.iter().filter(|e| e.attrs & PINNED != 0).count(), 1);
        keep(&r.0.join("a.txt"), None).unwrap();
        assert_eq!(r.attrs("a.txt") & (PINNED | UNPINNED), 0);
        // A folder means everything in it.
        keep(&r.0.join("sub"), Some(false)).unwrap();
        assert_eq!((r.attrs("sub") & UNPINNED, r.attrs("sub\\b.txt") & UNPINNED), (UNPINNED, UNPINNED));
        assert_eq!(std::fs::read(r.0.join("a.txt")).unwrap(), b"hello");
    }

    #[test]
    fn other_files_are_refused() {
        let p = std::env::temp_dir().join(format!("no-cloud-{}.txt", std::process::id()));
        std::fs::write(&p, "x").unwrap();
        assert_eq!(keep(&p, Some(true)).unwrap_err(), "No sync program looks after this file.");
        std::fs::remove_file(&p).unwrap();
    }
}
